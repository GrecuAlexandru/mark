//! Main-session accounting. A provider can repeat, correct, or omit a snapshot.
//! Accumulate only advances of a thread cursor. Turn-local snapshots replace
//! that turn's contribution, including any provisional values.
use crate::harness::Usage;
use serde::{Deserialize, Serialize};
use std::time::Instant;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Metrics {
    pub turns: u64,
    pub total: Usage,
    pub last: Usage,
    /// Separate provider sessions are not included in the lead's counters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delegated: Option<Box<Usage>>,
    #[serde(skip)]
    pub(crate) last_delegated: Option<u64>,
    pub elapsed_ms: u64,
    pub first_text_ms: Option<u64>,
    /// Unicode scalar values actually received as main assistant text.
    /// This counter never contributes to the provider's token ledger.
    pub visible_chars: u64,
    /// True between a resume/compaction and the next context report.
    /// The previous reading remains inspectable, marked as stale.
    pub context_stale: bool,
    cursor: Usage,
    /// Reviews run in a separate thread and cannot be resumed as the parent.
    #[serde(skip)]
    review_cursor: Option<Box<Usage>>,
}

pub struct Clock {
    pub(crate) started: Instant,
    before: Usage,
    before_delegated: Option<Box<Usage>>,
    independent: bool,
}
impl Metrics {
    pub fn start(&mut self, resume: bool) -> Clock {
        self.turns = self.turns.saturating_add(1);
        self.elapsed_ms = 0;
        self.first_text_ms = None;
        self.visible_chars = 0;
        self.last = Usage::default();
        self.last_delegated = None;
        self.review_cursor = None;
        self.context_stale = resume && self.total.context_used.is_some();
        if !resume {
            self.cursor = Usage::default();
            self.total.context_used = None;
            self.total.context_limit = None;
            self.total.context_estimated = false;
        }
        Clock {
            started: Instant::now(),
            before: self.total.clone(),
            before_delegated: self.delegated.clone(),
            independent: false,
        }
    }
    /// An owner-requested visual review starts a separate client thread.
    /// Its tokens count once, while the parent keeps its context and resume cursor.
    pub fn start_review(&mut self) -> Clock {
        let previous = self.context_stale;
        let mut clock = self.start(true);
        self.context_stale = previous;
        self.review_cursor = Some(Box::default());
        clock.independent = true;
        clock
    }
    pub(crate) fn report_delegates(&mut self, clock: &Clock, snapshot: &Usage) {
        let mut total = clock.before_delegated.clone().unwrap_or_default();
        total.add_spend(snapshot);
        self.delegated = Some(total);
        self.last_delegated = snapshot.total;
    }

    pub(crate) fn step_spend(&self) -> Option<u64> {
        match (self.last.total, self.last_delegated) {
            (Some(main), Some(team)) => Some(main.saturating_add(team)),
            (main, other) => main.or(other),
        }
    }

    pub fn tick(&mut self, clock: &Clock) {
        self.elapsed_ms = clock.started.elapsed().as_millis() as u64;
    }
    pub fn observe_text(&mut self, text: &str) {
        if !text.is_empty() {
            self.first_text_ms.get_or_insert(self.elapsed_ms);
            self.visible_chars = self
                .visible_chars
                .saturating_add(text.chars().count() as u64);
        }
    }

    /// A separate live rate for clients that only send tokens after generation.
    pub fn char_speed(&self) -> Option<f64> {
        (self.visible_chars > 0 && self.elapsed_ms > 0)
            .then_some(1000. * self.visible_chars as f64 / self.elapsed_ms as f64)
    }
    pub fn speed(&self) -> Option<f64> {
        (self.elapsed_ms > 0)
            .then(|| {
                self.last
                    .output
                    .map(|n| 1000. * n as f64 / self.elapsed_ms as f64)
            })
            .flatten()
    }
    pub fn report(&mut self, clock: &Clock, usage: &Usage) {
        self.tick(clock);
        // A replay can be newer than the turn baseline and still older than
        // the most recently accepted snapshot. Reject the whole stale frame,
        // including its context gauge. A smaller *context* alone is valid.
        let cursor = self
            .review_cursor
            .as_deref_mut()
            .unwrap_or(&mut self.cursor);
        if usage.reset_counters {
            // A full-window marker replaces Codex's raw counts, not the
            // running ledger. Resume from its synthetic baseline even if it
            // is less than the last real count.
            cursor.clone_from(usage);
        } else if usage.cumulative
            && usage
                .total
                .zip(cursor.total)
                .is_some_and(|(new, old)| new < old)
        {
            return;
        }
        macro_rules! counter {
            ($field:ident, $thread:expr) => {
                if let Some(value) = usage.$field {
                    let delta = if $thread {
                        let prev = cursor.$field.unwrap_or_default();
                        // A regressing cumulative counter is a stale or reset
                        // snapshot. Do not bill the entire thread a second time.
                        value
                            .checked_sub(prev)
                            .map(|step| self.last.$field.unwrap_or_default().saturating_add(step))
                    } else {
                        Some(value)
                    };
                    if let Some(delta) = delta {
                        self.last.$field = Some(delta);
                        self.total.$field = Some(
                            clock
                                .before
                                .$field
                                .unwrap_or_default()
                                .saturating_add(delta),
                        );
                        if $thread {
                            cursor.$field = Some(value);
                        }
                    }
                }
            };
        }
        // A context refresh with an unchanged ledger is not evidence that
        // the new run used exactly zero tokens.
        let context_only = usage.cumulative
            && usage.context_estimated
            && usage.total.unwrap_or_default() == cursor.total.unwrap_or_default();
        if !usage.reset_counters && !context_only {
            counter!(input, usage.cumulative);
            counter!(output, usage.cumulative);
            counter!(cached_input, usage.cumulative);
            counter!(cache_write, usage.cumulative);
            counter!(reasoning_output, usage.cumulative);
            counter!(total, usage.cumulative);
        }
        if usage.compactions > self.last.compactions {
            if usage.compactions.unwrap_or_default() > 0 && !clock.independent {
                self.context_stale = self.total.context_used.is_some();
                self.last.context_used = None;
                self.last.context_estimated = false;
            }
            counter!(compactions, false);
        }
        if usage.context_used.is_some() {
            self.last.context_used = usage.context_used;
            self.last.context_estimated = usage.context_estimated;
            if !clock.independent {
                self.total.context_used = usage.context_used;
                self.total.context_estimated = usage.context_estimated;
                // A resumed thread can change models. Do not silently use
                // the previous turn's window with the new request.
                self.total.context_limit = self.last.context_limit;
                self.context_stale = false;
            }
        }
        if usage.context_limit.is_some() {
            self.last.context_limit = usage.context_limit;
            if !clock.independent {
                if self.context_stale && self.total.context_limit != usage.context_limit {
                    self.total.context_used = None;
                    self.total.context_estimated = false;
                    self.context_stale = false;
                }
                self.total.context_limit = usage.context_limit;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn side_review_does_not_replace_the_parent_resume_baseline() {
        let mut m = Metrics::default();
        let count = |total, ctx| Usage {
            total: Some(total),
            context_used: Some(ctx),
            cumulative: true,
            ..Default::default()
        };
        let parent = m.start(false);
        m.report(&parent, &count(900, 600));
        let reviewer = m.start_review();
        m.report(&reviewer, &count(400, 200));
        m.report(&reviewer, &count(300, 120));
        assert_eq!(m.total.total, Some(1300));
        assert_eq!(m.total.context_used, Some(600));
        let back = m.start(true);
        m.report(&back, &count(950, 620));
        assert_eq!(m.total.total, Some(1350));
        assert_eq!(m.last.total, Some(50));
        assert_eq!(m.total.context_used, Some(620));
    }
    #[test]
    fn compaction_and_interrupted_resume_wait_for_fresh_context() {
        let mut m = Metrics::default();
        let first = m.start(false);
        m.report(&first, &report(90, 8, true));
        assert!(!m.context_stale);
        let compact = Usage {
            compactions: Some(2),
            ..Default::default()
        };
        m.report(&first, &compact);
        m.report(&first, &compact);
        assert!(m.context_stale);
        assert_eq!(m.last.context_used, None);
        assert_eq!(m.total.context_used, Some(90));
        m.report(
            &first,
            &Usage {
                context_used: Some(10),
                ..report(100, 10, true)
            },
        );
        assert!(!m.context_stale);
        assert_eq!(m.total.compactions, Some(2));
        assert_eq!(m.total.context_used, Some(10));
        m.start_review();
        assert!(!m.context_stale);
        m.start(true);
        assert!(m.context_stale);
        let mut reopened: Metrics =
            serde_json::from_slice(&serde_json::to_vec(&m).unwrap()).unwrap();
        assert!(reopened.context_stale);
        let next = reopened.start(true);
        reopened.report(&next, &report(120, 22, true));
        assert!(!reopened.context_stale);
        assert_eq!(reopened.total.total, Some(142));
    }
    use super::*;
    fn report(input: u64, output: u64, cumulative: bool) -> Usage {
        Usage {
            input: Some(input),
            output: Some(output),
            total: Some(input + output),
            context_used: Some(input),
            compactions: Some(1),
            cumulative,
            ..Default::default()
        }
    }
    #[test]
    fn reconnect_rejects_replayed_intermediate_counts_but_accepts_smaller_context() {
        let mut m = Metrics::default();
        let clock = m.start(false);
        m.report(&clock, &report(50, 20, true));
        let clock = m.start(true);
        m.report(&clock, &report(100, 40, true));
        m.report(&clock, &report(80, 30, true));
        assert_eq!(m.total.total, Some(140));
        assert_eq!(m.total.context_used, Some(100));
        assert_eq!(m.last.output, Some(20));
        let mut m: Metrics = serde_json::from_slice(&serde_json::to_vec(&m).unwrap()).unwrap();
        let clock = m.start(true);
        m.report(
            &clock,
            &Usage {
                context_used: Some(4),
                ..report(115, 42, true)
            },
        );
        assert_eq!(m.total.total, Some(157));
        assert_eq!(m.last.total, Some(17));
        assert_eq!(m.total.context_used, Some(4));
    }

    #[test]
    fn text_rate_is_separate_from_tokens_and_resets_on_follow_up() {
        let mut m = Metrics::default();
        let clock = m.start(false);
        m.elapsed_ms = 250;
        m.observe_text("");
        assert_eq!(m.first_text_ms, None);
        m.observe_text("One");
        m.elapsed_ms = 500;
        m.observe_text("✓");
        assert_eq!(m.first_text_ms, Some(250));
        assert_eq!(m.visible_chars, 4);
        assert_eq!(m.char_speed(), Some(8.));
        assert_eq!(m.speed(), None);
        assert_eq!(m.total.total, None);
        m.report(&clock, &report(15, 3, false));
        m.elapsed_ms = 1000;
        assert_eq!(m.speed(), Some(3.));
        m.start(true);
        assert_eq!(m.char_speed(), None);
        assert_eq!(m.visible_chars, 0);
        assert_eq!(m.total.total, Some(18));
    }

    #[test]
    fn repeated_turn_and_resume_usage_survive_storage_and_provider_switch() {
        let mut m = Metrics::default();
        let clock = m.start(false);
        for _ in 0..3 {
            m.report(&clock, &report(100, 30, true));
        }
        m.report(
            &clock,
            &Usage {
                context_limit: Some(1000),
                ..Default::default()
            },
        );
        assert_eq!(m.total.total, Some(130));
        assert_eq!(m.total.compactions, Some(1));
        let mut m: Metrics = serde_json::from_str(&serde_json::to_string(&m).unwrap()).unwrap();
        let clock = m.start(true);
        assert_eq!(m.total.context_limit, Some(1000));
        assert!(m.context_stale);
        m.report(&clock, &report(240, 70, true));
        m.report(&clock, &report(42, 1, true));
        assert_eq!(m.total.total, Some(310));
        assert_eq!(m.last.output, Some(40));
        m.elapsed_ms = 2000;
        assert_eq!(m.speed(), Some(20.0));
        // A fresh reading without its model window cannot inherit a limit
        // from the previous request, which might have used another model.
        assert_eq!(m.total.context_limit, None);
        let clock = m.start(false);
        assert!(m.total.context_limit.is_none());
        m.report(&clock, &report(50, 5, false));
        m.report(&clock, &report(65, 7, false));
        assert_eq!(m.total.total, Some(382));
        let clock = m.start(true);
        m.report(&clock, &report(42, 15, false));
        assert_eq!(m.last.total, Some(57));
        assert_eq!(m.total.total, Some(439));
        assert_eq!(m.total.compactions, Some(4));
        assert_eq!(m.turns, 4);
        assert_eq!(m.total.cached_input, None);
        assert_eq!(m.total.context_used, Some(42));
    }

    #[test]
    fn legacy_cursor_resumes_without_mixing_model_windows() {
        let mut m: Metrics = serde_json::from_str(r#"{
          "turns": 2,
          "total": {"input": 800, "output": 20, "total": 820, "context_used": 600, "context_limit": 1000},
          "cursor": {"input": 800, "output": 20, "total": 820}
        }"#).unwrap();
        let clock = m.start(true);
        assert!(m.context_stale);
        assert!(!m.total.context_estimated);
        let window = Usage {
            context_limit: Some(2000),
            ..Default::default()
        };
        m.report(&clock, &window);
        assert!(m.total.context_used.is_none());
        assert_eq!(m.total.context_limit, Some(2000));
        m.report(&clock, &report(880, 35, true));
        assert_eq!(m.total.context_used, Some(880));
        assert_eq!(m.total.context_limit, Some(2000));
        assert_eq!(m.total.total, Some(915));
        assert_eq!(m.last.total, Some(95));
    }
}
