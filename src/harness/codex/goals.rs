//! Native goals may immediately start work, including on an idle thread.
//! Exactly one activation is allowed per user dispatch. Mark never synthesizes
//! another user message to advance a Codex goal.
use super::*;

#[derive(Eq, PartialEq)]
pub(super) struct Snapshot {
    pub(super) status: String,
    tokens: u64,
    seconds: u64,
    updated_at: Option<i64>,
}

impl Snapshot {
    pub(super) fn read(goal: &Value, id: &str) -> Result<Self> {
        ensure!(
            goal["threadId"] == id,
            "Codex returned a goal for another conversation"
        );
        let status = string(&goal["status"]);
        ensure!(
            matches!(
                status,
                "active" | "paused" | "blocked" | "usageLimited" | "budgetLimited" | "complete"
            ),
            "Unknown Codex goal status. Check the conversation before continuing."
        );
        Ok(Self {
            status: status.into(),
            tokens: goal["tokensUsed"]
                .as_u64()
                .context("Missing Codex goal usage")?,
            seconds: goal["timeUsedSeconds"]
                .as_u64()
                .context("Missing Codex goal duration")?,
            updated_at: goal["updatedAt"].as_i64(),
        })
    }

    pub(super) fn emit(&self, emit: Sink<'_>) {
        emit(Signal::Goal {
            status: self.status.clone(),
            tokens: self.tokens,
            seconds: self.seconds,
        });
    }
}

pub(super) fn pause(id: &str) -> Value {
    json!({"threadId":id, "status":"paused", "origin":"automatic"})
}

// Unloaded, persisted threads support goal/get and goal/set. Reconcile *before*
// resume, so a process killed after dispatch cannot silently relaunch its goal.
pub(super) async fn reconcile(pipe: &mut Pipe, id: &str, t: &Turn, emit: Sink<'_>) -> Result<()> {
    let reply = call(pipe, 25, "thread/goal/get", json!({"threadId":id})).await?;
    let goal = reply
        .get("goal")
        .context("Could not verify the saved Codex goal")?;
    if goal.is_null() {
        return Ok(());
    }
    let previous = Snapshot::read(goal, id)?;
    if previous.status == "active" {
        let reply = call(pipe, 26, "thread/goal/set", pause(id)).await?;
        let paused = Snapshot::read(&reply["goal"], id)?;
        ensure!(
            paused.status != "active",
            "Codex did not pause the previous goal"
        );
        paused.emit(emit);
        emit(Signal::Status(
            "Reconciled the earlier Codex goal before resuming".into(),
        ));
    }
    if let NativeOperation::Goal {
        objective,
        token_budget,
        ..
    } = &t.options.operation
    {
        if goal["objective"] == objective.trim() {
            ensure!(
                previous.tokens < *token_budget,
                "The saved Codex goal has reached its token budget."
            );
            ensure!(
                previous.status != "complete",
                "Codex already completed this goal. Start a new goal explicitly."
            );
        } else {
            ensure!(
                previous.status == "complete",
                "A different Codex goal is saved here. Cancel it before starting a new one."
            );
        }
    }
    Ok(())
}

pub(super) struct Goal<'a> {
    objective: &'a str,
    budget: u64,
    max_turns: u32,
    turns: u32,
    snapshot: Option<Snapshot>,
    last_progress: Option<blake3::Hash>,
    empty: bool,
    last_total: u64,
    final_allowance: Option<u64>,
    pause_deferred: bool,
    pub(super) pause_requested: bool,
}

impl<'a> Goal<'a> {
    pub(super) fn new(t: &'a Turn) -> Option<Self> {
        let NativeOperation::Goal {
            objective,
            token_budget,
            max_turns,
        } = &t.options.operation
        else {
            return None;
        };
        Some(Self {
            objective: objective.trim(),
            budget: *token_budget,
            max_turns: *max_turns,
            turns: 0,
            snapshot: None,
            last_progress: None,
            empty: false,
            last_total: 0,
            final_allowance: None,
            pause_deferred: false,
            pause_requested: false,
        })
    }

    pub(super) fn active(&self) -> bool {
        self.snapshot.as_ref().is_none_or(|s| s.status == "active")
    }

    pub(super) fn update(&mut self, goal: &Value, feed: &Feed<'_>) -> Result<()> {
        let next = Snapshot::read(goal, feed.root)?;
        ensure!(
            goal["objective"] == self.objective
                && goal["tokenBudget"].as_u64() == Some(self.budget),
            "Codex changed the goal or its budget. Check the goal before resuming."
        );
        if let Some(previous) = &self.snapshot {
            if previous == &next
                || next.tokens < previous.tokens
                || next.seconds < previous.seconds
                || next
                    .updated_at
                    .zip(previous.updated_at)
                    .is_some_and(|(new, old)| new < old)
            {
                return Ok(());
            }
            ensure!(
                previous.status == "active" || next.status != "active",
                "Codex unexpectedly reactivated a stopped goal."
            );
        }
        // Disarming automatic continuation does not end the in-flight turn.
        // Keep pause and stop available until that turn actually returns.
        self.pause_deferred = self.final_allowance.is_some() && next.status == "paused";
        if !self.pause_deferred {
            next.emit(feed.emit);
        }
        ensure!(
            next.status != "active" || next.tokens < self.budget,
            "The Codex goal reached its token budget. Check the latest changes."
        );
        self.snapshot = Some(next);
        Ok(())
    }

    // Codex can admit its next continuation immediately on idle, before the
    // client sees turn/completed. Disarm continuation as the last allowed turn
    // starts. Pausing an existing goal does not interrupt that turn.
    pub(super) fn begin(&mut self, feed: &Feed<'_>) -> Result<bool> {
        ensure!(
            self.active() && self.turns < self.max_turns,
            "Codex exceeded the authorized goal turns."
        );
        self.turns += 1;
        (feed.emit)(Signal::GoalTurn);
        if self.turns == self.max_turns {
            let used = self.snapshot.as_ref().map_or(0, |s| s.tokens);
            self.final_allowance = Some(self.budget.saturating_sub(used));
            return Ok(true);
        }
        Ok(false)
    }

    // Codex stops charging a paused goal, even if its final turn is still
    // using the model. Bound it separately with confirmed root requests.
    // Do not add these observations to provider counters or infer cache hits.
    pub(super) fn usage(&mut self, usage: &Value) -> Result<()> {
        let Some(total) = usage["total"]["totalTokens"].as_u64() else {
            return Ok(());
        };
        if total <= self.last_total {
            return Ok(());
        }
        let increase = total - std::mem::replace(&mut self.last_total, total);
        let Some(remaining) = self.final_allowance.as_mut() else {
            return Ok(());
        };
        let last = &usage["last"];
        if let (Some(input), Some(cached), Some(output)) = (
            last["inputTokens"].as_u64(),
            last["cachedInputTokens"].as_u64(),
            last["outputTokens"].as_u64(),
        ) && cached <= input
            && input.saturating_add(output) <= increase
        {
            *remaining = remaining.saturating_sub((input - cached).saturating_add(output));
            ensure!(
                *remaining > 0,
                "Goal token budget reached during the final turn. Check the latest changes."
            );
        }
        Ok(())
    }

    pub(super) fn check_progress(&mut self, feed: &mut Feed<'_>) -> Result<()> {
        self.final_allowance = None;
        if std::mem::take(&mut self.pause_deferred)
            && let Some(s) = &self.snapshot
        {
            s.emit(feed.emit);
        }
        let progress = feed.progress.take().map(|hasher| hasher.finalize());
        if self.active() && !self.pause_requested {
            ensure!(
                !self.empty || progress.is_some(),
                "Codex returned two empty goal turns. Check the goal before resuming."
            );
            ensure!(
                progress.is_none() || self.last_progress != progress,
                "Codex repeated the previous result. Check the goal before resuming."
            );
        }
        self.empty = progress.is_none();
        self.last_progress = progress;
        Ok(())
    }
}
