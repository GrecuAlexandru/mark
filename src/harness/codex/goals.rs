//! Native goals may immediately start work, including on an idle thread.
//! Exactly one activation is allowed per user dispatch. Mark never synthesizes
//! another user message to advance a Codex goal.
use super::*;

#[derive(Eq, PartialEq)]
pub(super) struct Snapshot {
    pub(super) status: String,
    objective: String,
    budget: u64,
    tokens: u64,
    seconds: u64,
    created_at: Option<i64>,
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
            objective: goal["objective"]
                .as_str()
                .filter(|s| !s.trim().is_empty() && s.chars().count() <= MAX_GOAL_CHARS)
                .context("Invalid saved Codex goal objective")?
                .into(),
            budget: match goal.get("tokenBudget") {
                Some(Value::Null) => 0,
                value => value
                    .and_then(Value::as_u64)
                    .filter(|n| (1..=i64::MAX as u64).contains(n))
                    .context("Could not verify the saved Codex goal budget")?,
            },
            tokens: goal["tokensUsed"]
                .as_u64()
                .context("Missing Codex goal usage")?,
            seconds: goal["timeUsedSeconds"]
                .as_u64()
                .context("Missing Codex goal duration")?,
            created_at: goal["createdAt"].as_i64(),
            updated_at: goal["updatedAt"].as_i64(),
        })
    }

    fn matches(&self, binding: Option<&(String, u64)>) -> bool {
        binding.is_some_and(|(objective, budget)| {
            self.objective == objective.trim() && self.budget == *budget
        })
    }

    fn verify_version(&self, t: &Turn) -> Result<()> {
        if let Some(version) = t.options.expected_version {
            ensure!(
                version
                    .created
                    .is_none_or(|created| self.created_at == Some(created))
                    && version
                        .updated
                        .is_none_or(|updated| self.updated_at.is_some_and(|time| time >= updated))
                    && self.tokens >= version.tokens
                    && self.seconds >= version.seconds,
                "The saved Codex goal changed or its usage went backwards. Check the original session."
            );
        }
        Ok(())
    }

    pub(super) fn verify(&self, t: &Turn) -> Result<()> {
        ensure!(
            self.matches(t.options.expected_goal.as_ref())
                || (t.options.previous_budget == Some(self.budget)
                    && t.options
                        .expected_goal
                        .as_ref()
                        .is_some_and(|(objective, budget)| {
                            *budget == 0 && self.objective == objective.trim()
                        })),
            "The saved Codex goal or its budget differs from this conversation. Check the original session before continuing."
        );
        self.verify_version(t)
    }

    fn same_goal(&self, other: &Self) -> bool {
        self.objective == other.objective
            && self.budget == other.budget
            && self.created_at == other.created_at
    }

    pub(super) fn verifies_update(&self, next: &Self) -> bool {
        self.same_goal(next) && next.tokens >= self.tokens && next.seconds >= self.seconds
    }

    pub(super) fn confirms_activation(&self, next: &Self, operation: &NativeOperation) -> bool {
        if self.verifies_update(next) {
            return true;
        }
        matches!(
            operation,
            NativeOperation::Goal {
                token_budget: 0,
                ..
            }
        ) && next.budget == 0
            && self.objective == next.objective
            && self.created_at == next.created_at
            && next.tokens >= self.tokens
            && next.seconds >= self.seconds
            && self
                .updated_at
                .is_none_or(|old| next.updated_at.is_some_and(|new| new >= old))
    }

    pub(super) fn emit(&self, emit: Sink<'_>) {
        emit(Signal::GoalVersion(
            GoalVersion {
                tokens: self.tokens,
                seconds: self.seconds,
                created: self.created_at,
                updated: self.updated_at,
            },
            self.budget,
        ));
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

pub(super) enum Reconciliation {
    Satisfied,
    UpdateUnloaded(Snapshot),
    Resume(Option<Snapshot>),
}

async fn get(pipe: &mut Pipe, id: &str, request: u64) -> Result<Option<Snapshot>> {
    let reply = call(pipe, request, "thread/goal/get", json!({"threadId":id})).await?;
    let goal = reply
        .get("goal")
        .context("Could not verify the saved Codex goal")?;
    (!goal.is_null())
        .then(|| Snapshot::read(goal, id))
        .transpose()
}

// Unloaded persisted threads support get, set and clear. Never load a thread
// with an active goal, even temporarily, to avoid starting an idle turn.
pub(super) async fn reconcile(
    pipe: &mut Pipe,
    id: &str,
    t: &Turn,
    emit: Sink<'_>,
) -> Result<Reconciliation> {
    use NativeOperation::*;
    use Reconciliation::*;
    let op = &t.options.operation;
    let fresh = matches!(op, Goal { .. }) && t.options.fresh_goal;
    let Some(mut previous) = get(pipe, id, 25).await? else {
        if matches!(op, ClearGoal) {
            emit(Signal::Status(
                "Codex confirmed there is no saved goal to clear".into(),
            ));
            return Ok(Satisfied);
        }
        ensure!(
            fresh,
            "Codex has no saved goal to resume. Cancel the local goal and start a new one explicitly."
        );
        return Ok(Resume(None));
    };
    // A replacement may have stopped between the local dispatch checkpoint
    // and the write. Cancelling it must leave its completed predecessor alone.
    if t.options.previous_goal.is_some() {
        ensure!(
            previous.status == "complete" && previous.matches(t.options.previous_goal.as_ref()),
            "The previous goal changed before replacement. Check the original Codex session."
        );
        previous.verify_version(t)?;
        ensure!(
            matches!(op, ClearGoal),
            "Replacement was interrupted before activation. Cancel this goal and create a new one. The earlier completed goal is still saved."
        );
        emit(Signal::PreviousGoal);
        return Ok(Satisfied);
    }
    previous.verify(t)?;
    if fresh {
        ensure!(
            previous.status == "complete",
            "The earlier Codex goal is not complete. Check it before starting a new goal."
        );
        return Ok(Resume(Some(previous)));
    }
    match op {
        ClearGoal => return Ok(UpdateUnloaded(previous)),
        CompleteGoal if previous.status != "complete" => return Ok(UpdateUnloaded(previous)),
        Goal {
            objective,
            token_budget,
            ..
        } => ensure!(
            previous.objective == objective.trim()
                && (*token_budget == 0 || previous.budget == *token_budget),
            "The requested Codex goal does not match the saved objective and budget."
        ),
        _ => {}
    }
    if previous.status == "complete" && matches!(op, Goal { .. } | CompleteGoal) {
        previous.emit(emit);
        return Ok(Satisfied);
    }
    if previous.status == "active" {
        let reply = call(pipe, 26, "thread/goal/set", pause(id)).await?;
        let paused = Snapshot::read(&reply["goal"], id)?;
        ensure!(
            previous.verifies_update(&paused) && paused.status == "paused",
            "Codex did not confirm pausing the saved goal. Check the conversation."
        );
        previous = paused;
        emit(Signal::Status(
            "Reconciled the earlier Codex goal before resuming".into(),
        ));
    }
    if !matches!(op, Goal { .. }) || previous.status == "paused" {
        previous.emit(emit);
    }
    if matches!(op, Goal { token_budget, .. } if *token_budget != 0) {
        ensure!(
            previous.tokens.saturating_add(t.options.goal_reserve) < previous.budget
                && previous.status != "budgetLimited",
            "The saved Codex goal has reached its token budget."
        );
    }
    Ok(Resume(Some(previous)))
}

// Loading can reconcile the local database with the rollout. Read again on
// this pipe before the dispatch barrier. Never activate a changed binding.
pub(super) async fn verify_loaded(
    pipe: &mut Pipe,
    id: &str,
    expected: Option<&Snapshot>,
) -> Result<()> {
    ensure!(
        get(pipe, id, 27).await?.as_ref() == expected,
        "The saved Codex goal changed during resume. Check it before continuing."
    );
    Ok(())
}

// In 0.172.0 updating an existing objective retains tokens_used and the old
// creation timestamp. Retire only a verified completed predecessor, after
// the durable dispatch receipt. A lost reply must never cause a second write.
pub(super) async fn retire_completed(pipe: &mut Pipe, id: &str, saved: &Snapshot) -> Result<()> {
    ensure!(
        saved.status == "complete" && get(pipe, id, 19).await?.as_ref() == Some(saved),
        "The previous Codex goal changed. Check it before starting a replacement."
    );
    let response = call(
        pipe,
        20,
        "thread/goal/clear",
        json!({"threadId":id, "origin":"automatic"}),
    )
    .await?;
    ensure!(
        response["cleared"] == true && get(pipe, id, 21).await?.is_none(),
        "Codex did not confirm retiring the previous goal. Check the conversation."
    );
    Ok(())
}

// Do not dispatch a new objective until Mark durably knows the old one is
// gone. Identical objectives and budgets cannot tell those goals apart.
pub(super) async fn confirm_goal_slot(emit: Sink<'_>) -> Result<()> {
    let (receipt, wait) = tokio::sync::oneshot::channel();
    emit(Signal::GoalSlot(receipt));
    timeout(Duration::from_secs(12), wait)
        .await
        .context("Checkpoint timed out before activating the new goal")?
        .context("Stopped before activating the new goal")
}

// A final turn can outlive the pause acknowledgement. Native snapshots and
// root requests can arrive in either order. Charge only the part of measured
// requests not already covered by growth in the native counter.
struct FinalTurn {
    native_start: u64,
    measured: u64,
    last_request: u64,
    previous_total: u64,
    finished: bool,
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
    prior_reserve: u64,
    delegates: u64,
    reported_reserve: u64,
    final_turn: Option<FinalTurn>,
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
            prior_reserve: t.options.goal_reserve,
            delegates: 0,
            reported_reserve: t.options.goal_reserve,
            final_turn: None,
            pause_deferred: false,
            pause_requested: false,
        })
    }

    pub(super) fn active(&self) -> bool {
        self.snapshot.as_ref().is_some_and(|s| s.status == "active")
    }

    pub(super) fn update(&mut self, goal: &Value, feed: &Feed<'_>) -> Result<()> {
        // A bad acknowledgement or a changed identity must also disarm the
        // best-effort pause on teardown. Retain only verified snapshots.
        let prior = self.snapshot.take();
        let next = Snapshot::read(goal, feed.root)?;
        ensure!(
            next.objective == self.objective
                && next.budget == self.budget
                && prior.as_ref().is_none_or(|s| s.same_goal(&next)),
            "Codex changed the goal or its budget. Check the goal before resuming."
        );
        if let Some(previous) = prior {
            if previous == next
                || next.tokens < previous.tokens
                || next.seconds < previous.seconds
                || next
                    .updated_at
                    .zip(previous.updated_at)
                    .is_some_and(|(new, old)| new < old)
            {
                self.snapshot = Some(previous);
                return Ok(());
            }
            ensure!(
                previous.status == "active" || next.status != "active",
                "Codex unexpectedly reactivated a stopped goal."
            );
        }
        // Disarming automatic continuation does not end the in-flight turn.
        // Keep pause and stop available until that turn actually returns.
        self.pause_deferred =
            self.final_turn.as_ref().is_some_and(|f| !f.finished) && next.status == "paused";
        if !self.pause_deferred {
            next.emit(feed.emit);
        }
        self.snapshot = Some(next);
        self.check_budget(feed.emit)
    }

    // Codex can admit its next continuation immediately on idle, before the
    // client sees turn/completed. Disarm continuation as the last allowed turn
    // starts. Pausing an existing goal does not interrupt that turn.
    pub(super) fn begin(&mut self, feed: &Feed<'_>) -> Result<bool> {
        ensure!(
            self.active() && (self.max_turns == 0 || self.turns < self.max_turns),
            "Codex exceeded the authorized goal turns."
        );
        self.turns = self.turns.saturating_add(1);
        (feed.emit)(Signal::GoalTurn);
        if self.turns == self.max_turns {
            self.finalize_after_turn()?;
            return Ok(true);
        }
        Ok(false)
    }

    pub(super) fn budgeted(&self) -> bool {
        self.budget != 0
    }

    pub(super) fn limit_to_one(&mut self) {
        self.max_turns = 1;
    }

    pub(super) fn finalize_after_turn(&mut self) -> Result<()> {
        if self.final_turn.is_none() {
            self.final_turn = Some(FinalTurn {
                native_start: self
                    .snapshot
                    .as_ref()
                    .context("Missing active Codex goal")?
                    .tokens,
                measured: 0,
                last_request: 0,
                previous_total: self.last_total,
                finished: false,
            });
        }
        Ok(())
    }

    // Codex stops charging a paused goal, even if its final turn is still
    // using the model. Bound it separately with confirmed root requests.
    // Do not add these observations to provider counters or infer cache hits.
    pub(super) fn usage(&mut self, usage: &Value, emit: Sink<'_>) -> Result<()> {
        let Some(total) = usage["total"]["totalTokens"].as_u64() else {
            return Ok(());
        };
        // A context recomputation has no request cost. Treating its zero
        // components as a same-total correction would undo the last charge.
        if usage::codex_estimate(usage) {
            if usage::codex_full_window(usage) {
                self.last_total = total;
                if let Some(turn) = &mut self.final_turn {
                    turn.previous_total = total;
                    turn.last_request = 0;
                }
            }
            return Ok(());
        }
        if total < self.last_total {
            return Ok(());
        }
        let prior = std::mem::replace(&mut self.last_total, total);
        let Some(turn) = self.final_turn.as_mut() else {
            return Ok(());
        };
        if total > prior {
            turn.previous_total = prior;
            turn.last_request = 0;
        }
        let last = &usage["last"];
        if let (Some(input), Some(cached), Some(output)) = (
            last["inputTokens"].as_u64(),
            last["cachedInputTokens"].as_u64(),
            last["outputTokens"].as_u64(),
        ) && total > turn.previous_total
            && cached <= input
            && input
                .checked_add(output)
                .is_some_and(|sum| sum <= total - turn.previous_total)
        {
            // Same cumulative total is a duplicate or correction to the same
            // request. Replace its contribution instead of accumulating it.
            let cost = input - cached + output;
            turn.measured = turn
                .measured
                .saturating_sub(turn.last_request)
                .saturating_add(cost);
            turn.last_request = cost;
            self.check_budget(emit)?;
        }
        Ok(())
    }

    // External clients do not contribute to Codex's native goal counter.
    // Charge uncached input and output exactly once across snapshot corrections.
    pub(super) fn delegates(&mut self, spend: u64, emit: Sink<'_>) -> Result<()> {
        self.delegates = spend;
        self.check_budget(emit)
    }

    fn check_budget(&mut self, emit: Sink<'_>) -> Result<()> {
        let snapshot = self
            .snapshot
            .as_ref()
            .context("Missing active Codex goal")?;
        let mut reserve = self.prior_reserve.saturating_add(self.delegates);
        if let Some(turn) = &self.final_turn {
            let covered = snapshot.tokens.saturating_sub(turn.native_start);
            reserve = reserve.saturating_add(turn.measured.saturating_sub(covered));
        }
        if reserve != self.reported_reserve {
            self.reported_reserve = reserve;
            emit(Signal::GoalReserve(reserve));
        }
        if (snapshot.status == "active" || snapshot.status == "paused" && self.final_turn.is_some())
            && self.budgeted()
            && snapshot.tokens.saturating_add(self.reported_reserve) >= self.budget
        {
            self.finish_turn(emit);
            bail!("The Codex goal reached its token budget. Check the latest changes.");
        }
        Ok(())
    }

    pub(super) fn finish_turn(&mut self, emit: Sink<'_>) {
        if let Some(turn) = &mut self.final_turn {
            turn.finished = true;
        }
        if std::mem::take(&mut self.pause_deferred)
            && let Some(s) = &self.snapshot
        {
            s.emit(emit);
        }
    }

    pub(super) fn check_progress(&mut self, feed: &mut Feed<'_>) -> Result<()> {
        self.finish_turn(feed.emit);
        if !feed.measure_progress {
            return Ok(());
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn final_turn_preserves_spend_across_recomputation_and_window_reset() -> Result<()> {
        let task = Turn {
            options: TurnOptions {
                operation: NativeOperation::Goal {
                    objective: "Verify".into(),
                    token_budget: 70,
                    max_turns: 1,
                },
                ..Default::default()
            },
            provider: Provider::Codex,
            cwd: PathBuf::new(),
            prompt: String::new(),
            session: None,
            model: String::new(),
            effort: String::new(),
            images: vec![],
        };
        let mut goal = Goal::new(&task).unwrap();
        let emit = |_: Signal| {};
        let feed = Feed::new("root", &emit, &task);
        goal.update(
            &json!({
                "threadId":"root","status":"active","objective":"Verify",
                "tokenBudget":70,"tokensUsed":12,"timeUsedSeconds":1
            }),
            &feed,
        )?;
        assert!(goal.begin(&feed)?);
        let request = |total, output| {
            json!({
                "total":{"totalTokens":total},
                "last":{"inputTokens":20,"cachedInputTokens":5,"outputTokens":output}
            })
        };
        goal.usage(&request(2500, 10), &emit)?;
        assert_eq!(goal.reported_reserve, 25);
        goal.usage(
            &json!({
                "total":{"totalTokens":2500},
                "last":{"inputTokens":0,"cachedInputTokens":0,"outputTokens":0,"totalTokens":35}
            }),
            &emit,
        )?;
        assert_eq!(goal.reported_reserve, 25);
        goal.usage(
            &json!({
                "total":{"inputTokens":0,"outputTokens":0,"totalTokens":1000},
                "last":{"inputTokens":0,"cachedInputTokens":0,"outputTokens":0,"totalTokens":0},
                "modelContextWindow":1000
            }),
            &emit,
        )?;
        assert_eq!(goal.reported_reserve, 25);
        let error = goal.usage(&request(1038, 18), &emit).unwrap_err();
        assert!(error.to_string().contains("token budget"));
        assert_eq!(goal.reported_reserve, 58);
        Ok(())
    }
}
