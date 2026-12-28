//! The worker owns message history. This module turns it into rows, and keeps
//! only the reader's own state: position, open rows and parsed Markdown.
use super::*;
use crate::flow::{Line, changed_lines};
use gpui::{
    base::SelectableText,
    component::text::{TextView, TextViewState, TextViewStyle},
};

use std::{cell::OnceCell, time::Instant};

#[path = "conversation/explore.rs"]
mod explore;
#[path = "conversation/live.rs"]
mod live;
pub(in crate::ui) use live::patch;
use live::{clock, delta};

// Parsed Markdown outlives its row while it is off screen, up to this many
// messages per conversation.
const PARSED: usize = 160;
// The newest lines of a long output. The rest is one click away.
const TAIL: usize = 200;
const ARRIVAL: Duration = Duration::from_millis(180);

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
enum Kind {
    Explore,
    Edit,
    Command,
}

/// What one subagent did within a turn.
#[derive(Clone)]
struct Member {
    id: String,
    lines: Vec<Arc<Line>>,
}

/// One row of the page. Only the rows on screen are laid out.
#[derive(Clone)]
enum Block {
    Component,
    Empty,
    Message(Arc<Line>),
    Step(Arc<Line>),
    Run(Kind, Vec<Arc<Line>>),
    Crew(Vec<Member>),
    /// What a finished turn took.
    Turn(Arc<Line>),
    Status,
    Compare,
    Notes,
}

impl Block {
    // The first entry identifies a row while its content grows.
    fn key(&self) -> &str {
        match self {
            Self::Component => "@component",
            Self::Empty => "@empty",
            Self::Status => "@status",
            Self::Compare => "@compare",
            Self::Notes => "@notes",
            Self::Message(line) | Self::Step(line) | Self::Turn(line) => &line.key,
            Self::Run(_, lines) => &lines[0].key,
            Self::Crew(members) => &members[0].lines[0].key,
        }
    }
    fn contains(&self, key: &str) -> bool {
        match self {
            Self::Run(_, lines) => lines.iter().any(|l| l.key == key),
            Self::Crew(members) => members.iter().any(|m| m.lines.iter().any(|l| l.key == key)),
            _ => self.key() == key,
        }
    }
    // Snapshots share unchanged entries, so identity is enough.
    fn same(&self, other: &Self) -> bool {
        let equal = |a: &[Arc<Line>], b: &[Arc<Line>]| {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| Arc::ptr_eq(a, b))
        };
        match (self, other) {
            (Self::Message(a), Self::Message(b))
            | (Self::Step(a), Self::Step(b))
            | (Self::Turn(a), Self::Turn(b)) => Arc::ptr_eq(a, b),
            (Self::Run(k, a), Self::Run(l, b)) => k == l && equal(a, b),
            (Self::Crew(a), Self::Crew(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(a, b)| equal(&a.lines, &b.lines))
            }
            _ => self.fixed() && self.key() == other.key(),
        }
    }
    fn fixed(&self) -> bool {
        self.key().starts_with('@')
    }
}

fn kind(line: &Line) -> Option<Kind> {
    if explore::action(line).is_some() {
        return Some(Kind::Explore);
    }
    // Running, failed and waiting operations always keep their own row.
    if activity_status(&line.status).0 != "Done" {
        return None;
    }
    match line.kind.as_str() {
        "command" => Some(Kind::Command),
        "file" => Some(Kind::Edit),
        _ => None,
    }
}

/// Group consecutive routine work. Messages, failures and decisions stand on
/// their own. With `whole`, each subagent becomes one row per turn.
fn arrange<'a>(lines: impl Iterator<Item = &'a Arc<Line>>, whole: bool) -> Vec<Block> {
    let mut blocks: Vec<Block> = Vec::new();
    let mut crew = None;
    for line in lines {
        if whole && !line.identity().is_empty() {
            let at = *crew.get_or_insert_with(|| {
                blocks.push(Block::Crew(Vec::new()));
                blocks.len() - 1
            });
            let Block::Crew(members) = &mut blocks[at] else {
                unreachable!()
            };
            match members.iter_mut().find(|m| m.id == line.identity()) {
                Some(member) => member.lines.push(line.clone()),
                None => members.push(Member {
                    id: line.identity().to_owned(),
                    lines: vec![line.clone()],
                }),
            }
            continue;
        }
        if message(line) {
            if line.kind == "user" {
                crew = None;
            }
            blocks.push(Block::Message(line.clone()));
            continue;
        }
        if line.kind == "turn" {
            blocks.push(Block::Turn(line.clone()));
            continue;
        }
        let kind = kind(line);
        if let Some(kind) = kind {
            if let Some(Block::Run(k, run)) = blocks.last_mut()
                && *k == kind
            {
                run.push(line.clone());
                continue;
            }
            blocks.push(Block::Run(kind, vec![line.clone()]));
        } else {
            blocks.push(Block::Step(line.clone()));
        }
    }
    // Two or fewer commands say more by themselves than as a count.
    let mut rows = Vec::with_capacity(blocks.len());
    for block in blocks {
        match block {
            Block::Run(kind, run) if run.len() < if kind == Kind::Command { 3 } else { 2 } => {
                rows.extend(run.into_iter().map(Block::Step))
            }
            block => rows.push(block),
        }
    }
    rows
}

fn run_title(kind: Kind, lines: &[&Line]) -> String {
    match kind {
        Kind::Explore => explore::summary(lines),
        Kind::Command => format!("Ran {}", count_label(lines.len(), "command")),
        Kind::Edit => {
            let mut files = lines
                .iter()
                .map(|line| activity_title(line))
                .collect::<Vec<_>>();
            files.sort_unstable();
            files.dedup();
            match files.as_slice() {
                [one] => one.clone(),
                many => format!("Edited {}", count_label(many.len(), "file")),
            }
        }
    }
}

enum Bookmark {
    Tail,
    Row(String, ListOffset),
}

/// The scroll position and measured rows of one conversation or agent.
struct View {
    list: ListState,
    blocks: Vec<Block>,
    fresh: bool,
    bookmark: Option<Bookmark>,
    /// The entry that was just opened, until it has been brought into view.
    opened: Option<String>,
    /// Rows that arrived while the conversation was open, for as long as they
    /// take to fade in.
    born: HashMap<String, Instant>,
}
impl Default for View {
    fn default() -> Self {
        let list = ListState::new(0, ListAlignment::Top, px(320.));
        list.set_follow_mode(FollowMode::Tail);
        Self {
            list,
            blocks: Vec::new(),
            fresh: false,
            bookmark: None,
            opened: None,
            born: HashMap::new(),
        }
    }
}
impl View {
    fn evict(&mut self) {
        let bookmark = self.bookmark.take().unwrap_or_else(|| {
            let top = self.list.logical_scroll_top();
            if !self.list.is_following_tail()
                && let Some(row) = self.blocks.get(top.item_ix)
            {
                Bookmark::Row(row.key().to_owned(), top)
            } else {
                Bookmark::Tail
            }
        });
        *self = Self {
            bookmark: Some(bookmark),
            ..Self::default()
        };
    }

    fn restore_position(&mut self) {
        match self.bookmark.take() {
            Some(Bookmark::Tail) => self.list.set_follow_mode(FollowMode::Tail),
            Some(Bookmark::Row(key, mut top)) => {
                top.item_ix = self
                    .blocks
                    .iter()
                    .position(|b| b.contains(&key))
                    .unwrap_or_else(|| top.item_ix.min(self.blocks.len().saturating_sub(1)));
                self.list.scroll_to(top);
            }
            None => {}
        }
    }

    fn arriving(&self, block: &Block) -> bool {
        self.born
            .get(block.key())
            .is_some_and(|at| at.elapsed() < ARRIVAL)
    }

    // At the timeline limit a new entry evicts an old one. Keep measurements
    // for the shared interior. Rebuild both edges because grouping and the
    // first/last row padding can change even for an otherwise identical line.
    fn shifted(old: &[Block], next: &[Block]) -> Option<std::ops::Range<usize>> {
        if old.len() < 4 || next.len() < 3 {
            return None;
        }
        let start = 2 + old[2..old.len() - 1]
            .iter()
            .position(|b| b.same(&next[1]))?;
        let count = old[start..old.len() - 1]
            .iter()
            .zip(&next[1..next.len() - 1])
            .take_while(|(a, b)| a.same(b))
            .count();
        Some(start..start + count)
    }

    /// Replace only the rows that changed, and keep the reader in place.
    fn update(&mut self, next: Vec<Block>) {
        let old = &self.blocks;
        let start = old.iter().zip(&next).take_while(|(a, b)| a.same(b)).count();
        let end = old[start..]
            .iter()
            .rev()
            .zip(next[start..].iter().rev())
            .take_while(|(a, b)| a.same(b))
            .count();
        let (was, now) = (start..old.len() - end, start..next.len() - end);
        let grown = was.len() == now.len()
            && old[was.clone()]
                .iter()
                .zip(&next[now.clone()])
                .all(|(a, b)| a.key() == b.key());
        if grown {
            if !was.is_empty() {
                self.list.remeasure_items(was);
            }
        } else {
            let shifted = Self::shifted(&old[was.clone()], &next[now.clone()]);
            let at = Instant::now();
            self.born
                .retain(|_, born| at.duration_since(*born) < ARRIVAL);
            // The first page appears at once. Later rows fade in.
            if !old.is_empty() && self.bookmark.is_none() {
                // Include every member of groups that might have split.
                let mut known = HashSet::with_capacity(was.len());
                for block in &old[was.clone()] {
                    match block {
                        Block::Run(_, lines) => known.extend(lines.iter().map(|l| l.key.as_str())),
                        Block::Crew(members) => {
                            for member in members {
                                known.extend(member.lines.iter().map(|l| l.key.as_str()));
                            }
                        }
                        _ => {
                            known.insert(block.key());
                        }
                    }
                }
                let new = next[now.clone()]
                    .iter()
                    .filter(|b| !b.fixed() && !known.contains(b.key()))
                    .map(|b| (b.key().to_owned(), at));
                self.born.extend(new);
            }
            let top = self.list.logical_scroll_top();
            let anchor = (was.contains(&top.item_ix) && !self.list.is_following_tail())
                .then(|| old[top.item_ix].key());
            if let Some(keep) = shifted {
                // Splice from the end so the earlier indices stay valid.
                self.list
                    .splice(was.start + keep.end..was.end, now.len() - keep.len() - 1);
                self.list.splice(was.start..was.start + keep.start, 1);
            } else {
                self.list.splice(was, now.len());
            }
            if let Some(key) = anchor
                && let Some(ix) = next.iter().position(|b| b.contains(key))
            {
                self.list.scroll_to(ListOffset {
                    item_ix: ix,
                    offset_in_item: top.offset_in_item,
                });
            }
        }
        for (ix, _) in next.iter().enumerate().filter(|(_, b)| b.fixed()) {
            self.list.remeasure_items(ix..ix + 1);
        }
        self.blocks = next;
    }
}

struct ParsedRow {
    used: u64,
    // Recognize unchanged snapshots without retaining old output bodies.
    source: std::sync::Weak<Line>,
    state: Entity<TextViewState>,
}

#[derive(Default)]
struct Parsed {
    states: HashMap<String, ParsedRow>,
    clock: u64,
}
impl Parsed {
    fn get(&mut self, id: &str, line: &Arc<Line>, cx: &mut App) -> Entity<TextViewState> {
        self.clock += 1;
        if let Some(row) = self.states.get_mut(id) {
            row.used = self.clock;
            if row.source.as_ptr() != Arc::as_ptr(line) {
                row.state
                    .update(cx, |state, cx| state.set_text(message_body(line), cx));
                row.source = Arc::downgrade(line);
            }
            return row.state.clone();
        }
        if self.states.len() >= PARSED
            && let Some(oldest) = self
                .states
                .iter()
                .min_by_key(|(_, row)| row.used)
                .map(|(id, _)| id.clone())
        {
            self.states.remove(&oldest);
        }
        let state = cx.new(|cx| TextViewState::markdown(message_body(line), cx));
        self.states.insert(
            id.to_owned(),
            ParsedRow {
                used: self.clock,
                source: Arc::downgrade(line),
                state: state.clone(),
            },
        );
        state
    }
}

#[derive(Default)]
pub(in crate::ui) struct Conversation {
    pub(in crate::ui) draft_open: bool,
    pub(in crate::ui) pending_open: bool,
    // None shows the full exchange. The empty agent key is the orchestrator.
    pub(in crate::ui) agent: Option<String>,
    view: View,
    // Where the reader was in the other agents of this conversation.
    aside: HashMap<Option<String>, View>,
    // Each row can override the default density for this conversation.
    details: bool,
    exceptions: HashSet<String>,
    groups: HashMap<String, bool>,
    full: HashSet<String>,
    copied: Option<String>,
    parsed: Parsed,
    roster: OnceCell<Roster>,
}

impl Conversation {
    pub(super) fn evict(&mut self) {
        self.parsed = Parsed::default();
        self.roster.take();
        self.view.evict();
        for view in self.aside.values_mut() {
            view.evict();
        }
    }

    pub(in crate::ui) fn latest(&mut self) {
        self.view.bookmark = None;
        self.view.list.set_follow_mode(FollowMode::Tail);
    }
    #[cfg(all(test, feature = "ui-tests"))]
    pub(in crate::ui) fn following(&self) -> bool {
        self.view.list.is_following_tail()
    }
    pub(in crate::ui) fn details(&self) -> bool {
        self.details
    }

    /// The next frame rebuilds its rows from the current panel.
    pub(in crate::ui) fn changed(&mut self) {
        self.roster.take();
        self.view.fresh = false;
        self.invalidate_aside();
    }

    fn invalidate_aside(&mut self) {
        for view in self.aside.values_mut() {
            view.fresh = false;
        }
    }

    // A streaming reply usually replaces one Arc at the end of the timeline.
    // Verify the shared prefix against the panel we are about to replace, so
    // neither a second timeline nor a fresh set of grouped rows is needed.
    fn update_chat(&mut self, old: &Panel, next: &Panel, status: bool) -> bool {
        let view = &mut self.view;
        if !view.fresh
            || self.agent.is_some()
            || view.blocks.is_empty()
            || old.timeline.is_empty()
            || status != matches!(view.blocks.last(), Some(Block::Status))
            || old.timeline.len() != next.timeline.len()
        {
            return false;
        }
        let shared = old
            .timeline
            .iter()
            .zip(next.timeline.iter())
            .take_while(|(a, b)| Arc::ptr_eq(a, b))
            .count();
        let end = view.blocks.len();
        let mut start = end - usize::from(status);
        if shared != old.timeline.len() {
            let before = &old.timeline[shared];
            let after = &next.timeline[shared];
            if shared + 1 != old.timeline.len()
                || before.kind != "assistant"
                || after.kind != "assistant"
                || before.key != after.key
                || !after.identity().is_empty()
                || after.text.is_empty()
                || !matches!(view.blocks[..start].last(), Some(Block::Message(line)) if Arc::ptr_eq(line, before))
            {
                return false;
            }
            start -= 1;
            view.blocks[start] = Block::Message(after.clone());
        }
        if start < end {
            view.list.remeasure_items(start..end);
        }
        if old.participants != next.participants || old.tickets != next.tickets {
            self.roster.take();
        }
        self.invalidate_aside();
        true
    }

    pub(in crate::ui) fn show(&mut self, agent: Option<String>) {
        if agent == self.agent {
            return;
        }
        let next = self.aside.remove(&agent).unwrap_or_default();
        let left = std::mem::replace(&mut self.view, next);
        let from = std::mem::replace(&mut self.agent, agent);
        self.aside.insert(from, left);
    }

    fn open(&self, key: &str) -> bool {
        self.details != self.exceptions.contains(key)
    }

    fn toggle(&mut self, key: &str) {
        if !self.exceptions.remove(key) {
            self.exceptions.insert(key.into());
        }
    }

    pub(in crate::ui) fn toggle_details(&mut self) {
        self.details = !self.details;
        self.exceptions.clear();
        self.groups.clear();
        // Every row can change height, on screen or not.
        self.view.list.remeasure();
        for view in self.aside.values() {
            view.list.remeasure();
        }
    }

    fn group_open(&self, key: &str, lines: &[&Line]) -> bool {
        // A second read can turn a single operation into a group while its
        // output is being inspected. Keep that output visible.
        self.groups
            .get(key)
            .copied()
            .unwrap_or_else(|| self.details || lines.iter().any(|line| self.open(&line.key)))
    }
}

#[derive(Clone, Copy)]
pub(in crate::ui) struct Child<'a> {
    pub(in crate::ui) id: &'a str,
    parent: &'a str,
    pub(in crate::ui) depth: usize,
    pub(in crate::ui) elapsed: Option<i64>,
    pub(in crate::ui) name: &'a str,
    ordinal: Option<usize>,
    pub(in crate::ui) status: &'a str,
    pub(in crate::ui) assignment: &'a str,
    lifecycle: bool,
}

impl Child<'_> {
    pub(in crate::ui) fn label(&self) -> String {
        match self.ordinal {
            Some(n) => format!("{} {n}", self.name),
            None => self.name.to_owned(),
        }
    }
}

// One snapshot can show the same participants in several turns and in the
// live status row. Keep only the presentation data those rows share. Elapsed
// time in the sidebar still comes from the current clock.
#[derive(Default)]
struct Roster {
    members: HashMap<String, MemberLabel>,
    running: usize,
}

struct MemberLabel {
    ix: usize,
    name: String,
    note: String,
    status: (&'static str, u32),
}

impl MemberLabel {
    fn new(ix: usize, child: Child<'_>) -> Self {
        let task = child
            .assignment
            .strip_prefix("Subagent · ")
            .unwrap_or(child.assignment);
        Self {
            ix,
            name: child.label(),
            note: first_line(&uploads::display(task), 120),
            status: activity_status(child.status),
        }
    }
}

impl Conversation {
    fn roster(&self, panel: &Panel) -> &Roster {
        self.roster.get_or_init(|| {
            let mut roster = Roster::default();
            for (ix, child) in children(panel).into_iter().enumerate() {
                let label = MemberLabel::new(ix, child);
                if matches!(label.status.0, "Running" | "Starting") {
                    roster.running += 1;
                }
                roster.members.insert(child.id.to_owned(), label);
            }
            roster
        })
    }
}

fn gather<'a>(lines: impl Iterator<Item = &'a Arc<Line>>) -> Vec<Child<'a>> {
    let mut list = Vec::new();
    let mut positions = HashMap::new();
    for line in lines.filter(|l| !l.identity().is_empty()) {
        let ix = *positions.entry(line.identity()).or_insert_with(|| {
            list.push(Child {
                id: line.identity(),
                parent: &line.parent,
                depth: 0,
                elapsed: None,
                name: &line.agent,
                ordinal: None,
                status: "",
                assignment: "",
                lifecycle: false,
            });
            list.len() - 1
        });
        let child = &mut list[ix];
        // A child command can finish while its parent agent is still running.
        // Prefer the lifecycle record to the status of an individual tool.
        if line.kind == "subagent" {
            child.lifecycle = true;
            child.name = &line.agent;
            child.assignment = &line.title;
            child.status = &line.status;
        } else if !child.lifecycle && !line.status.is_empty() {
            child.status = &line.status;
        }
    }
    list
}
pub(in crate::ui) fn children(panel: &Panel) -> Vec<Child<'_>> {
    if panel.participants.is_empty() {
        return gather(panel.timeline.iter());
    }
    let mut list = Vec::with_capacity(panel.participants.len());
    let mut ids = HashSet::with_capacity(panel.participants.len());
    // A rollout can outlive the 600-row text window. Use the small durable
    // participant records for its tree, and always key selection by identity.
    let now = crate::subscriptions::now();
    for agent in &panel.participants {
        let child = Child {
            id: &agent.id,
            name: &agent.name,
            ordinal: None,
            parent: &agent.parent,
            status: if panel.tickets.iter().any(|(id, _)| id == &agent.id) {
                "waiting"
            } else {
                &agent.status
            },
            assignment: &agent.assignment,
            lifecycle: true,
            depth: 0,
            elapsed: (agent.started > 0).then(|| {
                agent
                    .ended
                    .unwrap_or(now)
                    .saturating_sub(agent.started)
                    .max(0)
            }),
        };
        ids.insert(child.id);
        list.push(child);
    }
    // Preserve the saved order even when an early line is scrolled out.
    // Number only duplicate display names. All actions keep the real ID.
    let old = gather(
        panel
            .timeline
            .iter()
            .filter(|l| !l.identity().is_empty() && !ids.contains(l.identity())),
    );
    ids.extend(old.iter().map(|c| c.id));
    list.extend(old);
    let mut names = HashMap::<&str, (usize, usize)>::new();
    for child in &list {
        names.entry(child.name).or_default().0 += 1;
    }
    for child in &mut list {
        if let Some((count, n)) = names.get_mut(child.name)
            && *count > 1
        {
            *n += 1;
            child.ordinal = Some(*n);
        }
    }
    let mut by_parent = HashMap::<&str, Vec<Child>>::new();
    for &child in &list {
        by_parent
            .entry(if ids.contains(child.parent) {
                child.parent
            } else {
                ""
            })
            .or_default()
            .push(child);
    }
    let mut stack = by_parent.remove("").unwrap_or_default();
    stack.reverse();
    let mut result = Vec::with_capacity(list.len());
    let mut seen = HashSet::new();
    while let Some(child) = stack.pop() {
        if !seen.insert(child.id) {
            continue;
        }
        result.push(child);
        if let Some(group) = by_parent.remove(child.id) {
            stack.extend(group.into_iter().rev().map(|mut c| {
                c.depth = child.depth + 1;
                c
            }));
        }
    }
    // Cyclic or missing ancestry cannot hide a transcript.
    result.extend(list.into_iter().filter(|c| !seen.contains(c.id)));
    result
}
/// The durable participant list and outstanding tickets are compared by
/// Shape. Only legacy name-based rows need a second check on text frames.
pub(in crate::ui) fn legacy_crew(panel: &Panel) -> impl Iterator<Item = (&str, &'static str)> {
    gather(panel.timeline.iter().filter(|line| line.actor.is_empty()))
        .into_iter()
        .map(|c| (c.name, activity_status(c.status).0))
}

pub(in crate::ui) fn activity_status(status: &str) -> (&'static str, u32) {
    match status.split(" · ").next().unwrap_or_default() {
        "failed" | "error" | "errored" => ("Failed", WARN),
        "denied" | "declined" => ("Denied", WARN),
        "running" | "streaming" | "inProgress" | "in_progress" | "active" => ("Running", FOCUS),
        "starting" => ("Starting", FOCUS),
        "done" | "complete" | "completed" | "success" => ("Done", MUTED),
        "waiting" => ("Waiting", AMBER),
        "queued" | "pending" => ("Queued", AMBER),
        "paused" => ("Paused", AMBER),
        "interrupted" | "stopped" | "cancelled" | "canceled" => ("Stopped", AMBER),
        "ended" | "closed" => ("Ended", MUTED),
        _ => ("", MUTED),
    }
}

fn tone(status: &str) -> u32 {
    activity_status(status).1
}

fn first_line(s: &str, max: usize) -> String {
    let first = s.lines().next().unwrap_or_default();
    if let Some((end, _)) = first.char_indices().nth(max) {
        format!("{}…", &first[..end])
    } else if first != s {
        format!("{first}…")
    } else {
        first.into()
    }
}

fn label(line: &Line) -> (&'static str, IconName) {
    match line.kind.as_str() {
        "command" => ("Command", IconName::Terminal),
        "file" => ("File", IconName::FileCode),
        "subagent" => ("Task", IconName::GitFork),
        "analysis" | "reasoning" => ("Summary", IconName::Brain),
        "compaction" | "compact" => ("Context", IconName::Layers),
        "plan" => ("Plan", IconName::ListChecks),
        "visual" => ("Visual", IconName::Eye),
        "system" => ("Session", IconName::MessageSquare),
        _ => ("Tool", IconName::Wrench),
    }
}

fn message(line: &Line) -> bool {
    matches!(line.kind.as_str(), "user" | "assistant")
}

fn message_body(line: &Line) -> &str {
    if line.text.is_empty() {
        &line.title
    } else {
        &line.text
    }
}

fn status_text(line: &Line) -> String {
    let (state, color) = activity_status(&line.status);
    if state.is_empty() {
        return first_line(&line.status, 32);
    }
    if let Some((_, detail)) = line.status.split_once(" · ") {
        return format!("{state} · {}", first_line(detail, 24));
    }
    // Older command events carry a nonzero exit code at the end of the
    // captured output. Never infer success or failure from arbitrary stdout.
    if line.kind == "command"
        && color == WARN
        && let Some(code) = line
            .text
            .trim_end()
            .lines()
            .next_back()
            .and_then(|s| s.strip_prefix("Exit code "))
            .and_then(|s| s.parse::<i32>().ok())
    {
        return format!("{state} · Exit {code}");
    }
    state.into()
}

/// The line that says what went wrong, not the one that counts failures.
fn diagnostic(output: &str) -> Option<&str> {
    let mut tail = output
        .lines()
        .rev()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with("Exit code "));
    let cause = tail
        .clone()
        .take(80)
        .filter(|line| {
            let lower = first_line(line, 120).to_lowercase();
            lower.contains("error:") || lower.starts_with("error[")
        })
        .last();
    if cause.is_some() {
        return cause;
    }
    tail.clone()
        .take(24)
        .find(|line| {
            let lower = first_line(line, 120).to_lowercase();
            lower.contains("error") || lower.contains("failed") || lower.contains("denied")
        })
        .or_else(|| tail.next())
}

fn headline(line: &Line) -> &str {
    let summary = matches!(line.kind.as_str(), "reasoning" | "analysis" | "plan")
        && matches!(
            line.title.as_str(),
            "Reasoning summary" | "Summary" | "Plan" | "Reasoning"
        );
    if (line.title.is_empty() || summary) && !line.text.trim().is_empty() {
        return line
            .text
            .trim()
            .lines()
            .next()
            .unwrap_or_default()
            .trim_start_matches(['#', '*', ' '])
            .trim_end_matches('*');
    }
    if !line.title.is_empty() {
        return &line.title;
    }
    match line.kind.as_str() {
        "compaction" | "compact" => "Conversation compaction",
        "reasoning" | "analysis" => "Reasoning summary",
        "subagent" => "Agent activity",
        _ => label(line).0,
    }
}

fn activity_title(line: &Line) -> String {
    let title = headline(line);
    let active = tone(&line.status) == FOCUS;
    let summary = match line.kind.as_str() {
        "command" => explore::command_title(title).to_owned(),
        "subagent" => title
            .strip_prefix("Subagent · ")
            .unwrap_or(title)
            .to_owned(),
        "file"
            if !title.starts_with("Read ") && title != "File edit" && title != "Patch output" =>
        {
            let file = title
                .strip_prefix("Edit ")
                .or_else(|| title.strip_prefix("Write "))
                .unwrap_or(title);
            let verb = match tone(&line.status) {
                FOCUS => "Editing",
                WARN | AMBER => "Edit",
                _ => "Edited",
            };
            format!("{verb} {file}")
        }
        "tool"
            if title.starts_with("Grep ")
                || title.starts_with("Glob ")
                || title.starts_with("Search · ") =>
        {
            let query = title
                .split_once(' ')
                .map(|(_, s)| s.trim_start_matches("· "))
                .unwrap_or_default();
            format!(
                "{} {query}",
                if active {
                    "Searching for"
                } else {
                    "Searched for"
                }
            )
        }
        _ => title.to_owned(),
    };
    first_line(&summary, 150)
}

fn glyph(line: &Line) -> IconName {
    match kind(line) {
        Some(Kind::Explore) => IconName::Search,
        _ if line.kind == "file" => IconName::FilePen,
        _ => label(line).1,
    }
}

/// Split a provider status such as "done · exit 0 · 1.6s".
fn duration(line: &Line) -> Option<&str> {
    line.status
        .rsplit_once(" · ")
        .map(|(_, last)| last)
        .filter(|s| {
            s.strip_suffix('s')
                .is_some_and(|s| s.parse::<f64>().is_ok())
        })
}
fn exit(line: &Line) -> Option<String> {
    let from_status = line
        .status
        .split(" · ")
        .find(|s| s.to_lowercase().starts_with("exit "))
        .map(str::to_owned);
    from_status.or_else(|| {
        (tone(&line.status) == WARN)
            .then(|| line.text.trim_end().lines().next_back())
            .flatten()
            .and_then(|s| s.strip_prefix("Exit code "))
            .filter(|s| s.parse::<i32>().is_ok())
            .map(|code| format!("exit {code}"))
    })
}

/// The size of a finished edit, when its patch was reported.
fn edited(line: &Line) -> (usize, usize) {
    if line.kind == "file" && !line.title.starts_with("Read ") {
        changed_lines(&line.text)
    } else {
        (0, 0)
    }
}
/// Thinking that came without a summary. Only its duration is known.
fn pondered(line: &Line) -> Option<String> {
    if line.kind != "reasoning" || !line.text.trim().is_empty() || line.title != "Thinking" {
        return None;
    }
    let seconds = duration(line)?.strip_suffix('s')?.parse::<f64>().ok()?;
    Some(format!(
        "Thought for {}",
        insights::duration(Some((seconds * 1000.) as u64))
    ))
}

/// A working directory relative to the project folder.
fn place(cwd: &str, folder: Option<&str>) -> String {
    match folder.and_then(|root| cwd.strip_prefix(root.trim_end_matches('/'))) {
        Some("" | "/") => "project root".into(),
        Some(inner) if inner.starts_with('/') => inner[1..].into(),
        _ => cwd.into(),
    }
}

/// The end of a long output, and how many lines come before it.
fn tail(output: &str, full: bool) -> (&str, usize) {
    if full {
        return (output, 0);
    }
    let Some((start, _)) = output.trim_end().rmatch_indices('\n').nth(TAIL - 1) else {
        return (output, 0);
    };
    (&output[start + 1..], output[..start].lines().count())
}

// Keep tables and code within the reading column. No external URL can be
// opened or fetched by an assistant's Markdown, even in a tool result.
fn markdown(state: &Entity<TextViewState>, streaming: bool) -> TextView {
    let mut code = StyleRefinement::default()
        .max_h(px(420.))
        .rounded(px(8.))
        .px(px(14.))
        .py(px(12.))
        .bg(rgb(WELL))
        .border_color(rgb(LINE))
        .text_size(px(CODE))
        .line_height(px(19.))
        .whitespace_nowrap();
    code.overflow.x = Some(Overflow::Scroll);
    code.overflow.y = Some(Overflow::Scroll);
    let mut table = StyleRefinement::default()
        .rounded(px(8.))
        .bg(rgb(BASE))
        .border_color(rgb(LINE));
    table.overflow.x = Some(Overflow::Scroll);
    let style = TextViewStyle::default()
        .paragraph_gap(rems(0.65))
        .heading_font_size(|level, _| {
            px(match level {
                1 => 18.,
                2 => 16.,
                _ => 14.,
            })
        })
        .table(table)
        .table_head(
            StyleRefinement::default()
                .bg(rgb(BASE))
                .text_color(rgb(MUTED)),
        )
        .code_block(code);
    TextView::new(state)
        .style(style)
        .inline_code_style(
            StyleRefinement::default()
                .text_color(rgb(INK))
                .bg(rgb(0x262626))
                .rounded(px(4.))
                .px(px(4.)),
        )
        .blockquote_style(
            StyleRefinement::default()
                .border_l_2()
                .border_color(rgb(EDGE))
                .text_color(rgb(BODY))
                .pl_3(),
        )
        .code_block_actions(|block, _, _| {
            let code = block.code();
            row()
                .gap_1()
                .pl(px(8.))
                .bg(rgb(WELL))
                .when_some(block.lang(), |r, lang| {
                    r.child(caption(first_line(&lang, 20)))
                })
                .child(
                    tool("copy-code", IconName::Copy, "Copy code").on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(code.to_string()))
                    }),
                )
        })
        .link(|_, _| None)
        .image_source(|_| IconName::Image.path().into())
        .selectable(true)
        .stream_fade(streaming)
        .scrollable(false)
}

impl Desk {
    pub(super) fn update_conversation(&mut self, next: &Panel) {
        if self.is_chat()
            && let Some(old) = self.agents.panels.get(&self.index)
        {
            let status = self.status_line(next).is_some();
            if self.agents.thread.update_chat(old, next, status) {
                return;
            }
        }
        self.agents.thread.changed();
    }

    pub(in crate::ui) fn choose_agent(&mut self, name: Option<String>, cx: &mut Context<Self>) {
        let Some(panel) = self.agents.panels.get(&self.index) else {
            return;
        };
        if let Some(name) = &name
            && !name.is_empty()
            && !children(panel).iter().any(|child| child.id == name)
        {
            return;
        }
        self.agents.thread.show(name);
        cx.notify();
    }

    fn arranged(&self) -> Vec<Block> {
        let mut blocks = Vec::new();
        let chat = self.is_chat();
        let agent = &self.agents.thread.agent;
        if !chat && agent.is_none() {
            blocks.push(Block::Component);
        }
        if let Some(panel) = self.agents.panels.get(&self.index) {
            let rows = arrange(
                panel
                    .timeline
                    .iter()
                    .filter(|line| agent.as_ref().is_none_or(|name| name == line.identity()))
                    // A provider can announce the assistant before the first token.
                    .filter(|line| {
                        !(line.kind == "assistant"
                            && line.text.is_empty()
                            && matches!(
                                line.title.as_str(),
                                "" | "Assistant" | "Claude" | "Codex" | "OpenCode"
                            ))
                    }),
                agent.is_none(),
            );
            if rows.is_empty() && agent.is_some() {
                blocks.push(Block::Empty);
            }
            blocks.extend(rows);
            if self.status_line(panel).is_some() {
                blocks.push(Block::Status);
            }
        }
        if !chat && agent.is_none() {
            blocks.push(Block::Compare);
            if !self.history.is_empty() {
                blocks.push(Block::Notes);
            }
        }
        blocks
    }

    /// The scrolling page. Runs only when this conversation changes or moves.
    pub(in crate::ui) fn stream(
        &mut self,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        if !self.agents.thread.view.fresh {
            let first = self.agents.thread.view.blocks.is_empty();
            let next = self.arranged();
            let page = !self.has_task();
            let restore = self.agents.thread.view.bookmark.is_some()
                && self
                    .agents
                    .panels
                    .get(&self.index)
                    .is_some_and(|p| !p.timeline.is_empty());
            let view = &mut self.agents.thread.view;
            view.update(next);
            view.fresh = true;
            if first && page {
                // A component page reads from the top until work starts.
                view.list.scroll_to(ListOffset::default());
            }
            // Metadata can arrive ahead of the transcript after eviction.
            if restore {
                view.restore_position();
            }
        }
        let list = self.agents.thread.view.list.clone();
        let away = !list.is_following_tail() && self.has_task();
        let items = cx.processor(|this: &mut Self, ix: usize, window, cx| {
            let Some(block) = this.agents.thread.view.blocks.get(ix).cloned() else {
                return div().into_any_element();
            };
            let last = ix + 1 == this.agents.thread.view.blocks.len();
            let arriving = this.agents.thread.view.arriving(&block);
            let content = this.block(&block, window, cx);
            let content = if arriving {
                div()
                    .child(content)
                    .with_animation(
                        SharedString::from(format!("arrive-{}", block.key())),
                        Animation::new(ARRIVAL).with_easing(gpui::ease_out_quint()),
                        |el, at| el.opacity(at),
                    )
                    .into_any_element()
            } else {
                content
            };
            // A list lays out its rows from the left, so the column that
            // centers itself needs a full-width row around it.
            div()
                .w_full()
                .child(
                    measure()
                        .when(ix == 0, |r| r.pt_4())
                        .when(last, |r| r.pb_4())
                        .child(content),
                )
                .into_any_element()
        });
        div()
            .id("conversation")
            .test_support()
            .relative()
            .size_full()
            .tab_group()
            .child(gpui::list(list.clone(), items).size_full())
            .when(self.agents.thread.view.opened.is_some(), |el| {
                let desk = cx.weak_entity();
                el.child(
                    canvas(
                        move |_, _, cx| {
                            let _ = desk.update(cx, |this, cx| this.reveal(cx));
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .size_0(),
                )
            })
            .vertical_scrollbar(&list)
            .when(away, |el| {
                el.child(
                    row()
                        .absolute()
                        .bottom(px(8.))
                        .left_0()
                        .right_0()
                        .justify_center()
                        .child(
                            Button::new("latest-activity")
                                .size(px(ROW))
                                .p_0()
                                .rounded(px(ROW / 2.))
                                .icon(IconName::ArrowDown)
                                .bg(rgb(RAISED))
                                .border_1()
                                .border_color(rgb(EDGE))
                                .shadow_md()
                                .cursor_pointer()
                                .tooltip("Go to the latest")
                                .accessibility_label("Go to the latest")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.agents.thread.latest();
                                    this.refresh(Region::Stream, cx);
                                })),
                        ),
                )
            })
    }

    fn block(&mut self, block: &Block, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        match block {
            Block::Component => self.component_head(cx).into_any_element(),
            Block::Compare => self.comparison(cx).into_any_element(),
            Block::Notes => self.notes().into_any_element(),
            Block::Status => self.status_row(window, cx).into_any_element(),
            Block::Turn(line) => self.turn_row(line, cx).into_any_element(),
            Block::Empty => caption("Nothing from this agent yet.")
                .py_2()
                .into_any_element(),
            Block::Message(line) => self.message_line(line, cx).into_any_element(),
            Block::Step(line) => self.tool_line(line, cx).into_any_element(),
            Block::Run(kind, lines) => self.run_row(*kind, lines, cx).into_any_element(),
            Block::Crew(members) => self.crew_rows(members, cx).into_any_element(),
        }
    }

    fn run_row(&mut self, kind: Kind, group: &[Arc<Line>], cx: &mut Context<Self>) -> Div {
        let lines = group.iter().map(|l| &**l).collect::<Vec<_>>();
        let (prefix, glyph) = match kind {
            Kind::Explore => ("explore", IconName::Search),
            Kind::Edit => ("edits", IconName::FilePen),
            Kind::Command => ("commands", IconName::Terminal),
        };
        let key = format!("{prefix}:{}", lines[0].key);
        let open = self.agents.thread.group_open(&key, &lines);
        let title = run_title(kind, &lines);
        let size = group
            .iter()
            .map(|line| edited(line))
            .fold((0, 0), |(a, r), (x, y)| (a + x, r + y));
        let mut area = column().w_full().min_w_0().child(self.disclosure(
            &key,
            (glyph, title),
            None,
            size,
            open,
            cx,
        ));
        if open {
            area = area.child(
                column()
                    .pl(px(22.))
                    .children(group.iter().map(|line| self.tool_line(line, cx))),
            );
        }
        area
    }

    /// Each subagent is one line. Opening it shows its own conversation.
    fn crew_rows(&mut self, members: &[Member], cx: &mut Context<Self>) -> Div {
        let mut rows = column().w_full().min_w_0().py_1();
        for member in members {
            let fallback;
            let label = match self
                .agents
                .panels
                .get(&self.index)
                .and_then(|p| self.agents.thread.roster(p).members.get(&member.id))
            {
                Some(label) => label,
                None => {
                    fallback = MemberLabel::new(0, gather(member.lines.iter()).remove(0));
                    &fallback
                }
            };
            let ix = label.ix;
            let name = &label.name;
            let (state, color) = label.status;
            // Say what it is doing now, or what it was asked to do.
            let note = if color == FOCUS
                && let Some(work) = member
                    .lines
                    .iter()
                    .rev()
                    .find(|l| l.kind != "subagent" && l.kind != "user")
            {
                activity_title(work)
            } else {
                label.note.clone()
            };
            let identity = member.id.clone();
            let group = SharedString::from(format!("crew-{ix}-{}", member.lines[0].key));
            rows = rows.child(
                row()
                    .id(format!("inspect-agent-{ix}"))
                    .group(group.clone())
                    .role(Role::Button)
                    .aria_label(format!("Open {name}"))
                    .aria_description(state)
                    .test_support()
                    .tab_index(0)
                    .h(px(ROW))
                    .w_full()
                    .min_w_0()
                    .cursor_pointer()
                    .rounded(px(4.))
                    .focus_visible(|r| r.bg(rgb(HOVER)))
                    .child(icon(IconName::GitFork, 14., MUTED))
                    .child(
                        text(first_line(name, 40), UI, INK)
                            .font_weight(FontWeight::MEDIUM)
                            .flex_shrink_0(),
                    )
                    .child(
                        text(note, UI, MUTED)
                            .min_w_0()
                            .truncate()
                            .group_hover(group, |s| s.text_color(rgb(BODY))),
                    )
                    .when(!matches!(state, "" | "Done" | "Ended"), |r| {
                        r.child(
                            text(state, META, if color == FOCUS { MUTED } else { color })
                                .flex_shrink_0(),
                        )
                    })
                    .child(icon(IconName::ChevronRight, 13., FAINT))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.choose_agent(Some(identity.clone()), cx)
                    })),
            );
            // A failure inside a subagent must not hide behind its row.
            for line in member
                .lines
                .iter()
                .filter(|l| l.kind != "subagent" && tone(&l.status) == WARN)
            {
                rows = rows.child(div().pl(px(22.)).child(self.tool_line(line, cx)));
            }
        }
        rows
    }

    fn copy_activity(
        &self,
        id: String,
        line: &Arc<Line>,
        value: fn(&Line) -> &str,
        hint: &'static str,
        cx: &Context<Self>,
    ) -> Button {
        let copied = self.agents.thread.copied.as_ref() == Some(&id);
        // Keep the exact snapshot the reader sees. Large output only needs
        // copying once the button is clicked.
        let line = line.clone();
        tool(
            id.clone(),
            if copied {
                IconName::Check
            } else {
                IconName::Copy
            },
            hint,
        )
        .on_click(cx.listener(move |this, _, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(value(&line).to_owned()));
            this.agents.thread.copied = Some(id.clone());
            this.refresh(Region::Stream, cx);
        }))
    }

    pub(in crate::ui) fn message_line(&mut self, line: &Arc<Line>, cx: &mut Context<Self>) -> Div {
        let group = SharedString::from(format!("message-row-{}", line.key));
        let copy = self.copy_activity(
            format!("copy-line-{}", line.key),
            line,
            message_body,
            "Copy message",
            cx,
        );
        let id = format!("message-{}", line.key);
        if line.kind == "user" {
            let body = line.clone();
            let actions = row()
                .gap(px(2.))
                .children(clock(line.at).map(|time| figures(time, MUTED).pr_1()))
                .child(copy)
                .when(self.has_task(), |r| {
                    r.child(
                        tool(
                            format!("reuse-{}", line.key),
                            IconName::Undo2,
                            "Put back in the message field",
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| this.reuse(message_body(&body), window, cx),
                        )),
                    )
                });
            return row()
                .group(group.clone())
                .justify_end()
                .pt_4()
                .pb_3()
                .gap_1()
                .child(revealed(group, actions))
                .child(
                    div()
                        .rounded(px(RADIUS_L))
                        .max_w(relative(0.8))
                        .min_w_0()
                        .bg(rgb(0x242424))
                        .px(px(14.))
                        .py(px(8.))
                        .text_size(px(READ))
                        .line_height(px(22.))
                        .when_some(
                            self.upload_previews(message_body(line), cx),
                            |bubble, strip| {
                                // A reused picture can appear more than once in the same list.
                                bubble.child(
                                    div()
                                        .id(format!("pictures-{}", line.key))
                                        .pb_1()
                                        .child(strip),
                                )
                            },
                        )
                        .child(
                            SelectableText::new(id, uploads::display(message_body(line)))
                                .in_paint_order(),
                        ),
                );
        }
        let color = tone(&line.status);
        let state = self.agents.thread.parsed.get(&id, line, cx);
        column()
            .group(group.clone())
            .relative()
            .w_full()
            .min_w_0()
            .py(px(6.))
            .text_size(px(READ))
            .text_color(rgb(INK))
            .line_height(px(23.))
            .child(markdown(&state, color == FOCUS))
            // Only chat-scoped uploads may appear here. Markdown URLs and
            // arbitrary checkout or host paths still never load resources.
            .when_some(
                self.upload_previews(message_body(line), cx),
                |row, strip| row.child(div().id(format!("pictures-{}", line.key)).child(strip)),
            )
            .child(
                // In the margin, so showing it moves nothing.
                revealed(group, copy).absolute().top(px(5.)).right(px(-28.)),
            )
            .when(color == WARN || color == AMBER, |r| {
                r.child(text(status_text(line), META, color))
            })
    }

    fn disclosure(
        &self,
        key: &str,
        (glyph, title): (IconName, String),
        line: Option<&Line>,
        size: (usize, usize),
        open: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let key = key.to_owned();
        let grouped = line.is_none();
        let color = line.map_or(MUTED, |line| tone(&line.status));
        let command = line.is_some_and(|l| l.kind == "command");
        let live = color == FOCUS;
        let state = line.map(status_text).unwrap_or_default();
        let prefix = match (command, live) {
            (true, true) => "Running ",
            (true, false) if state.starts_with("Denied") || state.starts_with("Queued") => {
                "Requested "
            }
            (true, false) => "Ran ",
            _ => "",
        };
        let show_state = matches!(color, WARN | AMBER) && !state.is_empty();
        // How long a summary was thought about. Commands say it when opened.
        let took = line
            .filter(|l| l.kind == "reasoning" && !live)
            .and_then(duration)
            .map(str::to_owned);
        let group = SharedString::from(format!("toggle-{key}"));
        let ink = if live || open { BODY } else { MUTED };
        row()
            .id(format!("activity-{key}"))
            .group(group.clone())
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .h(px(26.))
            .gap(px(8.))
            .role(Role::Button)
            .tab_index(0)
            .aria_expanded(open)
            .aria_label(format!("{prefix}{title}"))
            .aria_description(state.clone())
            .cursor_pointer()
            .rounded(px(4.))
            .focus_visible(|r| r.bg(rgb(HOVER)))
            .child(icon(glyph, 14., if show_state { color } else { MUTED }))
            .child(
                row()
                    .min_w_0()
                    .gap(px(5.))
                    .when(!prefix.is_empty(), |r| {
                        r.child(
                            text(prefix.trim_end(), UI, ink)
                                .flex_shrink_0()
                                .group_hover(group.clone(), |s| s.text_color(rgb(INK))),
                        )
                    })
                    .child(
                        text(title, if command { CODE } else { UI }, ink)
                            .min_w_0()
                            .truncate()
                            .when(command, |r| r.font_family(MONO))
                            .group_hover(group, |s| s.text_color(rgb(INK))),
                    ),
            )
            .when(show_state, |r| {
                r.child(text(state, META, color).flex_shrink_0())
            })
            .children(delta(size))
            .children(took.map(|s| figures(s, MUTED)))
            .child(icon(
                if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                },
                13.,
                FAINT,
            ))
            .on_click(cx.listener(move |this, _, _, cx| {
                if grouped {
                    this.agents.thread.groups.insert(key.clone(), !open);
                } else {
                    this.agents.thread.toggle(&key);
                }
                // Read what was opened, instead of being pulled to the end.
                if !open {
                    this.agents.thread.view.list.pause_following_tail();
                    let line = if grouped {
                        key.split_once(':').map_or(key.as_str(), |(_, first)| first)
                    } else {
                        &key
                    };
                    this.agents.thread.view.opened = Some(line.to_owned());
                }
                this.refresh(Region::Stream, cx);
                if this.finder.is_some() {
                    cx.notify();
                }
            }))
            .test_support()
    }

    /// Bring opened output into view as far as its heading can stay visible.
    /// Runs after the list has measured the row at its new height.
    fn reveal(&mut self, cx: &mut Context<Self>) {
        let view = &mut self.agents.thread.view;
        let Some(key) = view.opened.take() else {
            return;
        };
        let row = view.blocks.iter().position(|b| b.contains(&key));
        let Some(row) = row.and_then(|ix| view.list.bounds_for_item(ix)) else {
            return;
        };
        let port = view.list.viewport_bounds();
        let hidden = (row.bottom() - port.bottom()).min(row.top() - port.top());
        if hidden > px(0.) {
            view.list.scroll_by(hidden);
            let pane = self.panes.stream.clone();
            cx.defer(move |cx| pane.update(cx, |_, cx| cx.notify()));
        }
    }

    pub(in crate::ui) fn tool_line(&mut self, line: &Arc<Line>, cx: &mut Context<Self>) -> Div {
        if let Some(words) = pondered(line) {
            // Nothing was reported that could be opened.
            return column().child(
                row()
                    .id(format!("thought-{}", line.key))
                    .h(px(26.))
                    .gap(px(8.))
                    .child(icon(IconName::Brain, 14., MUTED))
                    .child(text(words, UI, MUTED))
                    .test_support(),
            );
        }
        let open = self.agents.thread.open(&line.key);
        let command = line.kind == "command";
        let mut area = column()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .child(self.disclosure(
                &line.key,
                (glyph(line), activity_title(line)),
                Some(line),
                edited(line),
                open,
                cx,
            ));
        if line.kind == "visual"
            && let Some((_, key)) = line.key.split_once('/')
            && key.starts_with("visual-")
        {
            let key = key.to_owned();
            area = area.child(
                row().pl(px(22.)).child(
                    action(format!("evidence-{}", line.key), "Open browser evidence")
                        .ghost()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_evidence(key.clone(), 0, cx)
                        })),
                ),
            );
        }
        if open {
            area = area.child(self.activity_output(line, cx));
        } else if tone(&line.status) == WARN
            && let Some(problem) = diagnostic(&line.text)
        {
            area = area.child(
                text(
                    first_line(problem, 200),
                    if command { CODE } else { UI },
                    WARN,
                )
                .when(command, |r| r.font_family(MONO))
                .pl(px(22.))
                .min_w_0()
                .truncate()
                .pb_1(),
            );
        }
        area
    }

    fn activity_output(&mut self, line: &Arc<Line>, cx: &mut Context<Self>) -> AnyElement {
        let command = line.kind == "command";
        let rich = matches!(
            line.kind.as_str(),
            "reasoning" | "analysis" | "plan" | "subagent" | "compact" | "compaction"
        );
        let has_body = !line.text.is_empty() && (line.text != line.title || command);
        if rich && has_body {
            let id = format!("output-{}", line.key);
            let state = self.agents.thread.parsed.get(&id, line, cx);
            let group = SharedString::from(format!("detail-{}", line.key));
            return column()
                .id(format!("result-{}", line.key))
                .test_support()
                .group(group.clone())
                .relative()
                .pl(px(22.))
                .pt_1()
                .pb_3()
                .text_color(rgb(BODY))
                .text_size(px(UI))
                .line_height(px(21.))
                .child(markdown(&state, false))
                .child(
                    revealed(
                        group,
                        self.copy_activity(
                            format!("copy-line-{}", line.key),
                            line,
                            |line| &line.text,
                            "Copy details",
                            cx,
                        ),
                    )
                    .absolute()
                    .top_0()
                    .right(px(-28.)),
                )
                .into_any_element();
        }
        let show_title = !line.title.is_empty()
            && (command
                || !has_body
                || line.title.contains('\n')
                || line.title.chars().count() > 70);
        let mut detail = column()
            .w_full()
            .min_w_0()
            .mt(px(2.))
            .mb_2()
            .bg(rgb(WELL))
            .border_1()
            .border_color(rgb(LINE))
            .rounded(px(8.))
            .overflow_hidden();
        if show_title {
            detail = detail.child(
                row()
                    .items_start()
                    .pl_3()
                    .pr_1()
                    .py_1()
                    .gap_2()
                    .when(command, |r| {
                        r.child(
                            text("$", CODE, MUTED)
                                .font_family(MONO)
                                .line_height(px(24.)),
                        )
                    })
                    .child(
                        div()
                            .id(format!("full-title-{}", line.key))
                            .min_w_0()
                            .flex_1()
                            .max_h(px(120.))
                            .overflow_y_scroll()
                            .py(px(2.))
                            .text_color(rgb(INK))
                            .text_size(px(CODE))
                            .line_height(px(20.))
                            .font_family(MONO)
                            .child(
                                SelectableText::new(
                                    format!("title-{}", line.key),
                                    line.title.clone(),
                                )
                                .in_paint_order(),
                            ),
                    )
                    .child(self.copy_activity(
                        format!("copy-title-{}", line.key),
                        line,
                        |line| &line.title,
                        if command {
                            "Copy command"
                        } else {
                            "Copy title"
                        },
                        cx,
                    )),
            );
        }
        let live = tone(&line.status) == FOCUS;
        let full = self.agents.thread.full.contains(&line.key);
        let (body, hidden) = tail(&line.text, full);
        let mut output = column()
            .id(format!("result-{}", line.key))
            .test_support()
            .min_w_0()
            .flex_1()
            .max_h(px(320.))
            .overflow_y_scroll()
            .font_family(MONO)
            .text_size(px(CODE))
            .line_height(px(19.))
            .text_color(rgb(BODY));
        if hidden > 0 {
            let key = line.key.clone();
            output = output.child(
                div()
                    .id(format!("full-output-{key}"))
                    .role(Role::Button)
                    .test_support()
                    .cursor_pointer()
                    .text_color(rgb(MUTED))
                    .hover(|s| s.text_color(rgb(INK)))
                    .child(format!("Show {hidden} earlier lines"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.agents.thread.full.insert(key.clone());
                        this.refresh(Region::Stream, cx);
                        if this.finder.is_some() {
                            cx.notify();
                        }
                    })),
            );
        }
        output = if has_body && edited(line) != (0, 0) {
            output.child(live::patch(format!("output-{}", line.key), body))
        } else if has_body {
            output.child(
                SelectableText::new(format!("output-{}", line.key), body.to_owned())
                    .in_paint_order(),
            )
        } else {
            output.child(text(
                match (command, live) {
                    (true, true) => "Waiting for output",
                    (true, false) => "No output",
                    (false, true) => "Waiting for details",
                    (false, false) => "No further details",
                },
                CODE,
                MUTED,
            ))
        };
        detail = detail.child(
            row()
                .items_start()
                .pl_3()
                .pr_1()
                .py_2()
                .gap_1()
                .when(show_title, |r| r.border_t_1().border_color(rgb(LINE)))
                .child(output)
                .when(has_body, |r| {
                    r.child(self.copy_activity(
                        format!("copy-line-{}", line.key),
                        line,
                        |line| &line.text,
                        if command {
                            "Copy output"
                        } else {
                            "Copy details"
                        },
                        cx,
                    ))
                }),
        );
        if command {
            let folder = self
                .agents
                .panels
                .get(&self.index)
                .and_then(|p| p.workspace.as_deref());
            // Only what the provider reported. A missing value is not a zero.
            let mut facts = Vec::new();
            if !line.cwd.is_empty() {
                facts.push(place(&line.cwd, folder));
            }
            facts.push(match exit(line) {
                Some(exit) => first_line(&exit, 24),
                None if live => "Running".into(),
                None => activity_status(&line.status).0.into(),
            });
            facts.extend(duration(line).map(str::to_owned));
            facts.retain(|s| !s.is_empty());
            if !facts.is_empty() {
                detail = detail.child(
                    row()
                        .h(px(26.))
                        .px_3()
                        .border_t_1()
                        .border_color(rgb(LINE))
                        .child(figures(facts.join("  ·  "), MUTED).min_w_0().truncate()),
                );
            }
        }
        detail.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(n: usize) -> Line {
        Line {
            key: format!("line-{n}"),
            kind: "assistant".into(),
            text: format!("Answer {n}"),
            ..Default::default()
        }
    }

    #[::core::prelude::v1::test]
    fn streaming_updates_only_the_last_reply_and_keeps_the_reader_in_place() {
        let panel = Panel {
            timeline: (0..600).map(reply).collect::<Vec<_>>().into(),
            ..Default::default()
        };
        let mut thread = Conversation::default();
        let mut blocks = arrange(panel.timeline.iter(), true);
        blocks.push(Block::Status);
        thread.view.update(blocks);
        thread.view.fresh = true;
        thread.view.list.scroll_to(ListOffset {
            item_ix: 300,
            offset_in_item: px(17.),
        });
        let mut next = panel.clone();
        Arc::make_mut(&mut next.timeline[599]).text.push_str(" …");
        assert!(thread.update_chat(&panel, &next, true));
        assert!(thread.view.blocks[599].same(&Block::Message(next.timeline[599].clone())));
        assert!(thread.view.born.is_empty());
        assert_eq!(thread.view.list.item_count(), 601);
        assert_eq!(thread.view.list.logical_scroll_top().item_ix, 300);
        assert_eq!(
            thread.view.list.logical_scroll_top().offset_in_item,
            px(17.)
        );
        assert!(!thread.view.list.is_following_tail());
        thread.latest();
        assert!(thread.update_chat(&next, &panel, true));
        assert!(thread.view.list.is_following_tail());

        // A changed prefix, disappearing status, hidden reply or new actor
        // needs a full grouping pass. Never leave a partial update behind.
        assert!(!thread.update_chat(&panel, &next, false));
        let mut revised = next.clone();
        Arc::make_mut(&mut revised.timeline[0]).kind = "user".into();
        assert!(!thread.update_chat(&panel, &revised, true));
        Arc::make_mut(&mut next.timeline[599]).actor = "child".into();
        assert!(!thread.update_chat(&panel, &next, true));
        let last = Arc::make_mut(&mut next.timeline[599]);
        last.actor.clear();
        last.text.clear();
        assert!(!thread.update_chat(&panel, &next, true));
        assert!(thread.view.blocks[599].same(&Block::Message(panel.timeline[599].clone())));
    }

    #[::core::prelude::v1::test]
    fn shifting_a_full_timeline_preserves_anchors_and_fades_only_new_entries() {
        let lines: Vec<_> = (0..602).map(|n| Arc::new(reply(n))).collect();
        let mut view = View::default();
        let window = |offset: usize| arrange(lines[offset..offset + 600].iter(), true);
        view.update(window(0));
        view.list.scroll_to(ListOffset {
            item_ix: 351,
            offset_in_item: px(9.),
        });
        let next = window(1);
        assert_eq!(View::shifted(&view.blocks, &next), Some(2..599));
        view.update(next);
        assert_eq!(view.list.item_count(), 600);
        assert_eq!(view.list.logical_scroll_top().item_ix, 350);
        assert_eq!(view.list.logical_scroll_top().offset_in_item, px(9.));
        assert_eq!(view.born.len(), 1);
        assert!(view.born.contains_key("line-600"));
        view.list.set_follow_mode(FollowMode::Tail);
        view.update(window(2));
        assert!(view.list.is_following_tail());
        assert_eq!(view.list.item_count(), 600);
    }

    #[::core::prelude::v1::test]
    fn evicting_parked_views_releases_bodies_and_restores_each_position() {
        let mut thread = Conversation::default();
        let lines: Vec<_> = (0..10).map(|n| Arc::new(reply(n))).collect();
        let body = Arc::downgrade(&lines[4]);
        thread.view.update(arrange(lines.iter(), true));
        thread.view.list.scroll_to(ListOffset {
            item_ix: 4,
            offset_in_item: px(7.),
        });
        thread.toggle("line-4");
        thread.show(Some("child".into()));
        thread.view.update(arrange(lines.iter(), false));
        thread.evict();
        drop(lines);
        assert!(body.upgrade().is_none());
        assert!(thread.view.blocks.is_empty());
        assert!(thread.aside[&None].blocks.is_empty());

        let restored: Vec<_> = (1..11).map(|n| Arc::new(reply(n))).collect();
        thread.view.update(arrange(restored.iter(), false));
        thread.view.restore_position();
        assert!(thread.view.list.is_following_tail());
        thread.show(None);
        // A metadata-only frame before the read completes keeps the bookmark.
        thread.view.update(vec![Block::Status]);
        thread.view.update(arrange(restored.iter(), true));
        thread.view.restore_position();
        assert_eq!(thread.view.list.logical_scroll_top().item_ix, 3);
        assert_eq!(thread.view.list.logical_scroll_top().offset_in_item, px(7.));
        assert!(!thread.view.list.is_following_tail());
        assert!(thread.open("line-4"));
        assert!(thread.view.born.is_empty());
    }

    #[::core::prelude::v1::test]
    fn roster_refreshes_on_tickets_and_preserves_duplicate_name_ordinals() {
        let panel = Panel {
            participants: ["a", "b", "c"]
                .map(|id| crate::flow::Participant {
                    id: id.into(),
                    parent: if id == "c" { "a".into() } else { String::new() },
                    name: "Aster".into(),
                    status: "running".into(),
                    ..Default::default()
                })
                .into(),
            timeline: vec![reply(0)].into(),
            ..Default::default()
        };
        let mut thread = Conversation::default();
        thread.view.update(arrange(panel.timeline.iter(), true));
        thread.view.fresh = true;
        let roster = thread.roster(&panel);
        assert_eq!(roster.running, 3);
        assert_eq!(roster.members["c"].ix, 1);
        assert_eq!(roster.members["c"].name, "Aster 3");
        let mut next = panel.clone();
        next.tickets.push(("c".into(), "Review".into()));
        assert!(thread.update_chat(&panel, &next, false));
        let roster = thread.roster(&next);
        assert_eq!(roster.running, 2);
        assert_eq!(roster.members["c"].status.0, "Waiting");
        assert_eq!(roster.members["b"].name, "Aster 2");
        thread.changed();
        assert!(thread.roster.get().is_none());
    }

    #[::core::prelude::v1::test]
    fn new_groups_preserve_expanded_output_and_allow_collapsing() {
        let a = Line {
            key: "first".into(),
            ..Default::default()
        };
        let b = Line {
            key: "second".into(),
            ..Default::default()
        };
        let lines = [&a, &b];
        let mut view = Conversation::default();
        assert!(!view.group_open("group", &lines));
        view.toggle("first");
        assert!(view.group_open("group", &lines));
        view.groups.insert("group".into(), false);
        assert!(!view.group_open("group", &lines));
        view.toggle_details();
        assert!(view.group_open("group", &lines) && view.open("second"));
    }

    #[::core::prelude::v1::test]
    fn activity_density_and_individual_overrides_are_independent() {
        let mut view = Conversation::default();
        assert!(!view.open("first"));
        view.toggle("first");
        assert!(view.open("first") && !view.open("second"));
        view.toggle_details();
        assert!(view.open("first") && view.open("second"));
        view.toggle("first");
        assert!(!view.open("first") && view.open("second"));
        view.toggle_details();
        assert!(!view.open("first") && !view.open("second"));
    }

    #[::core::prelude::v1::test]
    fn command_failure_and_exit_status_rely_on_provider_metadata() {
        let mut line = Line {
            kind: "command".into(),
            status: "done".into(),
            text: "error · no target\n\nExit code 3\n".into(),
            ..Default::default()
        };
        assert_eq!(status_text(&line), "Done");
        line.status = "failed".into();
        assert_eq!(status_text(&line), "Failed · Exit 3");
        assert_eq!(diagnostic(&line.text), Some("error · no target"));
        line.status = "failed · exit 7".into();
        assert_eq!(status_text(&line), "Failed · exit 7");
    }

    #[::core::prelude::v1::test]
    fn provider_summaries_and_context_changes_are_distinct() {
        let mut line = Line {
            kind: "reasoning".into(),
            title: "Reasoning summary".into(),
            text: "**Reviewing tests**".into(),
            ..Default::default()
        };
        assert_eq!(label(&line).0, "Summary");
        assert_eq!(headline(&line), "Reviewing tests");
        line.kind = "compaction".into();
        line.title = "Context compacted".into();
        assert_eq!(label(&line).0, "Context");
        assert_eq!(headline(&line), "Context compacted");
    }
}
