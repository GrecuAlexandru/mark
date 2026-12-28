//! Translate only public counters from the subscription clients. A snapshot
//! replaces the preceding snapshot. The engine tracks baselines across resumes.
use super::*;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Usage {
    /// Includes cache reads and writes. Output includes reasoning tokens.
    pub input: Option<u64>,
    pub output: Option<u64>,
    pub cached_input: Option<u64>,
    pub cache_write: Option<u64>,
    pub reasoning_output: Option<u64>,
    pub total: Option<u64>,
    /// Context gauges refer to the latest model request.
    pub context_used: Option<u64>,
    pub context_limit: Option<u64>,
    /// Codex can recompute retained context locally between model requests.
    pub context_estimated: bool,
    /// A synthetic counter baseline carries no new spend. Only the resulting
    /// cursor belongs on disk, never this event flag.
    #[serde(skip)]
    pub reset_counters: bool,
    /// Always per turn, even for thread-cumulative token counters.
    pub compactions: Option<u64>,
    pub cumulative: bool,
}

impl Usage {
    /// Combine independent ledgers. Context, estimate flags, and cumulative
    /// cursors have meaning only within their original provider session.
    pub(crate) fn add_spend(&mut self, other: &Self) {
        fn add(field: &mut Option<u64>, value: Option<u64>) {
            if let Some(n) = value {
                *field = Some(field.unwrap_or_default().saturating_add(n));
            }
        }
        add(&mut self.input, other.input);
        add(&mut self.output, other.output);
        add(&mut self.cached_input, other.cached_input);
        add(&mut self.cache_write, other.cache_write);
        add(&mut self.reasoning_output, other.reasoning_output);
        add(&mut self.total, other.total);
        add(&mut self.compactions, other.compactions);
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Limit {
    pub provider: Provider,
    /// Opaque identifier from the authenticated client, never a credential.
    /// Legacy status-line snapshots and anonymous clients have no binding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    pub window_minutes: Option<u64>,
    pub label: String,
    pub used_percent: Option<f64>,
    pub resets_at: Option<i64>,
    pub status: String,
}

fn positive(v: &Value) -> Option<u64> {
    v.as_u64().filter(|n| *n > 0)
}

fn reset(v: &Value) -> Option<i64> {
    v.as_i64().filter(|t| *t > 0)
}

pub(super) fn codex_limits(reply: &Value) -> Vec<Limit> {
    let mut limits = vec![];
    let mut seen = HashSet::new();
    let default = &reply["rateLimits"];
    // Newer clients return the default snapshot twice, also keyed by limit ID.
    let buckets = reply["rateLimitsByLimitId"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| (k.as_str(), v));
    for (fallback, snapshot) in std::iter::once(("codex", default)).chain(buckets) {
        let id = snapshot["limitId"].as_str().unwrap_or(fallback);
        let name = match id {
            "codex" => "Codex".into(),
            _ => label(
                snapshot["limitName"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(id),
            ),
        };
        // A low percentage does not imply the backend allows included use.
        // Keep explicit restrictions alongside the reported window, without
        // turning a missing permission field into an availability claim.
        let status = if snapshot["spendControlReached"] == true {
            "spend_control_reached".into()
        } else if let Some(reason) = snapshot["rateLimitReachedType"].as_str() {
            label(reason)
        } else if id == "codex" && reply["ordinaryUsageAllowed"] == false {
            "included_usage_unavailable".into()
        } else {
            String::new()
        };
        for key in ["primary", "secondary"] {
            let w = &snapshot[key];
            if !w.is_object() || !seen.insert((id, key)) {
                continue;
            }
            let window_minutes = positive(&w["windowDurationMins"]);
            limits.push(Limit {
                provider: Provider::Codex,
                account: None,
                label: if window_minutes.is_none() {
                    format!("{name} · {key}")
                } else {
                    name.clone()
                },
                window_minutes,
                used_percent: w["usedPercent"].as_f64().filter(|x| *x >= 0.),
                resets_at: reset(&w["resetsAt"]),
                status: status.clone(),
            });
        }
    }
    limits
}

pub(super) fn claude_limit(info: &Value) -> Option<Limit> {
    let kind = info["rateLimitType"]
        .as_str()
        .or_else(|| info["rate_limit_type"].as_str())
        .unwrap_or_default();
    let (minutes, name) = match kind {
        "five_hour" => (Some(300), "Claude".into()),
        "seven_day" => (Some(10080), "Claude".into()),
        "seven_day_opus" => (Some(10080), "Claude Opus".into()),
        "seven_day_sonnet" => (Some(10080), "Claude Sonnet".into()),
        "" => (None, "Claude".into()),
        other => (
            None,
            format!("Claude · {}", label(&other.replace('_', " "))),
        ),
    };
    Some(Limit {
        provider: Provider::Claude,
        account: None,
        label: name,
        window_minutes: minutes,
        used_percent: info["utilization"]
            .as_f64()
            .filter(|x| (0.0..=1.0).contains(x))
            .map(|x| x * 100.),
        resets_at: reset(&info["resetsAt"]).or_else(|| reset(&info["resets_at"])),
        status: label(info["status"].as_str()?),
    })
}

/// SDKUsageReport percentages are already on a 0–100 scale. Preserve provider
/// order and scope. No reset estimate or credit spend is inferred locally.
pub(super) fn claude_report(report: &Value) -> Option<Vec<Limit>> {
    let rows = report["rate_limits"]["limits"].as_array()?;
    let mut windows = Vec::new();
    for row in rows {
        let Some(kind) = row["kind"].as_str() else {
            continue;
        };
        let scope = &row["scope"];
        let names = ["model", "surface"]
            .iter()
            .filter_map(|&key| {
                scope[key]["display_name"]
                    .as_str()
                    .filter(|s| !s.is_empty())
            })
            .collect::<Vec<_>>()
            .join(" · ");
        let (window_minutes, name) = match kind {
            "session" => (Some(300), "Claude".into()),
            "weekly_all" => (Some(10080), "Claude".into()),
            "weekly_scoped" if !names.is_empty() => {
                (Some(10080), format!("Claude {}", label(&names)))
            }
            other => (
                None,
                format!("Claude · {}", label(&other.replace('_', " "))),
            ),
        };
        let resets_at = row["resets_at"]
            .as_str()
            .and_then(|s| s.parse::<jiff::Timestamp>().ok())
            .map(|t| t.as_second());
        windows.push(Limit {
            provider: Provider::Claude,
            account: None,
            label: name,
            window_minutes,
            resets_at,
            used_percent: row["percent"]
                .as_f64()
                .filter(|n| (0.0..=100.0).contains(n)),
            status: label(row["severity"].as_str().unwrap_or_default()),
        });
    }
    Some(windows)
}

#[derive(Default)]
pub(super) struct Codex {
    prev: Option<Usage>,
    recomputed: bool,
    compactions: HashSet<String>,
}

fn codex_total(bucket: &Value) -> Option<u64> {
    bucket["totalTokens"].as_u64().or_else(|| {
        bucket["inputTokens"]
            .as_u64()?
            .checked_add(bucket["outputTokens"].as_u64()?)
    })
}

// codex-rs/core/src/session/mod.rs::recompute_token_usage reports a local
// estimate with all component counters explicitly zero. Missing fields are
// not proof of an estimate (older clients can send only totalTokens).
fn zero_components(bucket: &Value) -> bool {
    bucket["inputTokens"].as_u64() == Some(0)
        && bucket["outputTokens"].as_u64() == Some(0)
        && [
            "cachedInputTokens",
            "cacheWriteInputTokens",
            "reasoningOutputTokens",
        ]
        .iter()
        .all(|&key| bucket[key].as_u64().unwrap_or_default() == 0)
}

pub(super) fn codex_estimate(usage: &Value) -> bool {
    zero_components(&usage["last"])
}

// TokenUsageInfo::fill_to_context_window replaces the cumulative count with
// the window size, even if the previous cumulative count was much larger.
// Its "last" is a synthetic difference, not a measured request.
pub(super) fn codex_full_window(usage: &Value) -> bool {
    positive(&usage["modelContextWindow"])
        .is_some_and(|window| usage["total"]["totalTokens"].as_u64() == Some(window))
        && zero_components(&usage["total"])
        && codex_estimate(usage)
}

impl Codex {
    pub(super) fn snapshot(&mut self, usage: &Value, emit: Sink<'_>) {
        let total = &usage["total"];
        let reset_counters = codex_full_window(usage);
        let context_limit = positive(&usage["modelContextWindow"]);
        let context_estimated = codex_estimate(usage);
        let context_used = if reset_counters {
            context_limit
        } else {
            codex_total(&usage["last"])
        };
        let current = Usage {
            input: total["inputTokens"].as_u64(),
            output: total["outputTokens"].as_u64(),
            cached_input: total["cachedInputTokens"].as_u64(),
            cache_write: total["cacheWriteInputTokens"].as_u64(),
            reasoning_output: total["reasoningOutputTokens"].as_u64(),
            total: codex_total(total),
            context_used,
            context_limit,
            context_estimated,
            reset_counters,
            compactions: Some(self.compactions.len() as u64),
            cumulative: true,
        };
        if !reset_counters
            && self
                .prev
                .as_ref()
                .and_then(|u| u.total)
                .zip(current.total)
                .is_some_and(|(previous, next)| next < previous)
        {
            return;
        }
        if self.prev.as_ref() != Some(&current)
            && (current.total.is_some()
                || current.input.is_some()
                || current.output.is_some()
                || current.context_used.is_some()
                || current.context_limit.is_some())
        {
            self.recomputed = current.context_estimated && !current.reset_counters;
            self.prev = Some(current.clone());
            emit(Signal::Usage(Box::new(current)));
        }
    }

    pub(super) fn compacted(&mut self, id: &str, emit: Sink<'_>) {
        if id.is_empty() || !self.compactions.insert(id.into()) {
            return;
        }
        let previous = self.prev.get_or_insert_with(Usage::default);
        previous.compactions = Some(self.compactions.len() as u64);
        // Keep the raw snapshot for deduplication. A rate-limit update can
        // repeat it after this item, without a new model request.
        let mut current = previous.clone();
        // Codex recomputes context *before* completing the compaction item.
        // Keep that estimate, but never carry the previous request's gauge
        // or a synthetic full-window warning across the boundary.
        if !std::mem::take(&mut self.recomputed) {
            current.context_used = None;
            current.context_estimated = false;
        }
        current.cumulative = true;
        emit(Signal::Usage(Box::new(current)));
    }
}

// A Claude stream contains multiple model requests. message_delta counters
// are cumulative *within* one request, including when a tool interrupts text.
// Reapply each snapshot to its starting point instead of summing deltas.
#[derive(Default)]
pub(super) struct Claude {
    current: Usage,
    messages: HashSet<String>,
    active: Option<ClaudeStream>,
    compactions: HashSet<String>,
    sent: Option<Usage>,
}

struct ClaudeStream {
    id: String,
    before: Usage,
    input: ClaudeInput,
    output: Option<u64>,
    reported_context: Option<u64>,
}

#[derive(Default)]
struct ClaudeInput {
    raw: Option<u64>,
    cached: Option<u64>,
    writes: Option<u64>,
}

impl ClaudeInput {
    // Anthropic separates uncached input and both cache buckets. Later
    // events may only specify one bucket, with the others null or absent.
    fn update(&mut self, usage: &Value) {
        self.raw = usage["input_tokens"].as_u64().or(self.raw);
        self.cached = usage["cache_read_input_tokens"].as_u64().or(self.cached);
        self.writes = usage["cache_creation_input_tokens"]
            .as_u64()
            .or(self.writes);
    }

    fn total(&self) -> Option<u64> {
        self.raw?
            .checked_add(self.cached.unwrap_or_default())?
            .checked_add(self.writes.unwrap_or_default())
    }
}

fn add(previous: Option<u64>, next: Option<u64>) -> Option<u64> {
    match next {
        Some(n) => previous.unwrap_or_default().checked_add(n),
        None => previous,
    }
}

impl ClaudeStream {
    fn apply(&self, u: &mut Usage) {
        let input = self.input.total();
        u.input = add(self.before.input, input);
        u.cached_input = add(self.before.cached_input, self.input.cached);
        u.cache_write = add(self.before.cache_write, self.input.writes);
        u.output = add(self.before.output, self.output);
        if let Some(used) = self.reported_context.or(input) {
            u.context_used = Some(used);
            u.context_estimated = false;
        }
    }
}

impl Claude {
    fn message(&mut self, msg: &Value, streaming: bool) {
        let Some(id) = msg["id"].as_str().filter(|id| !id.is_empty()) else {
            return;
        };
        // One assistant envelope per content block, with placeholder output
        // tokens. Trust only message_delta and the terminal result for output.
        if let Some(stream) = self.active.as_mut().filter(|s| s.id == id) {
            // A block can supply a missing cache bucket, even if the raw
            // input arrived earlier. Older blocks must not undo corrections
            // from message_delta.
            let mut reported = ClaudeInput::default();
            reported.update(&msg["usage"]);
            stream.input.raw = stream.input.raw.or(reported.raw);
            stream.input.cached = stream.input.cached.or(reported.cached);
            stream.input.writes = stream.input.writes.or(reported.writes);
            stream.apply(&mut self.current);
            return;
        }
        if !self.messages.insert(id.to_owned()) {
            return;
        }
        let mut input = ClaudeInput::default();
        input.update(&msg["usage"]);
        let stream = ClaudeStream {
            id: id.into(),
            before: self.current.clone(),
            input,
            output: None,
            reported_context: None,
        };
        stream.apply(&mut self.current);
        if streaming {
            self.active = Some(stream);
        }
    }

    pub(super) fn observe(&mut self, v: &Value, model: &str, emit: Sink<'_>) {
        match v["type"].as_str() {
            Some("assistant") => {
                self.message(&v["message"], false);
                // Structured /context reports take precedence over a nominal
                // model limit as they reflect the actual auto-compact window.
                let context = &v["context_usage"];
                if let Some(used) = context["total_tokens"].as_u64() {
                    if let Some(stream) = self.active.as_mut()
                        && v["message"]["id"] == stream.id
                    {
                        stream.reported_context = Some(used);
                    }
                    self.current.context_used = Some(used);
                    self.current.context_estimated = false;
                    self.current.context_limit =
                        positive(&context["raw_max_tokens"]).or(self.current.context_limit);
                }
            }
            Some("stream_event") => {
                let event = &v["event"];
                match event["type"].as_str() {
                    Some("message_start") => self.message(&event["message"], true),
                    Some("message_delta") => {
                        let Some(stream) = &mut self.active else {
                            return;
                        };
                        let usage = &event["usage"];
                        stream.input.update(usage);
                        if let Some(n) = usage["output_tokens"].as_u64() {
                            stream.output = Some(n.max(stream.output.unwrap_or_default()));
                        }
                        stream.apply(&mut self.current);
                    }
                    Some("message_stop") => {
                        self.active = None;
                        return;
                    }
                    _ => return,
                }
            }
            Some("system") if v["subtype"] == "compact_boundary" => {
                let Some(id) = v["uuid"].as_str().filter(|id| !id.is_empty()) else {
                    return;
                };
                if !self.compactions.insert(id.into()) {
                    return;
                }
                self.active = None;
                // The CLI's post-compaction size describes the rebuilt
                // context. Only the next model request measures its input.
                self.current.context_used = positive(&v["compact_metadata"]["post_tokens"]);
                self.current.context_estimated = self.current.context_used.is_some();
            }
            Some("result") => {
                // result.usage replaces provisional whole-invocation values.
                // modelUsage can include prior turns and subagents.
                let usage = &v["usage"];
                let u = &mut self.current;
                // A partial terminal frame can correct any one bucket. Its
                // uncached input alone cannot replace previously measured
                // cache reads and writes.
                let mut input = ClaudeInput {
                    raw: u
                        .input
                        .and_then(|n| n.checked_sub(u.cached_input.unwrap_or_default()))
                        .and_then(|n| n.checked_sub(u.cache_write.unwrap_or_default())),
                    cached: u.cached_input,
                    writes: u.cache_write,
                };
                input.update(usage);
                u.input = input.total().or(u.input);
                u.cached_input = input.cached.or(u.cached_input);
                u.cache_write = input.writes.or(u.cache_write);
                u.output = usage["output_tokens"].as_u64().or(u.output);
                u.context_limit = u
                    .context_limit
                    .or_else(|| positive(&v["modelUsage"][model]["contextWindow"]));
            }
            _ => return,
        }
        let u = &mut self.current;
        if u.input.is_none()
            && u.output.is_none()
            && u.context_limit.is_none()
            && u.context_used.is_none()
            && self.compactions.is_empty()
        {
            return;
        }
        u.total = u.input.zip(u.output).and_then(|(i, o)| i.checked_add(o));
        u.compactions = Some(self.compactions.len() as u64);
        if self.sent.as_ref() != Some(u) {
            self.sent = Some(u.clone());
            emit(Signal::Usage(Box::new(u.clone())));
        }
    }
}

#[cfg(test)]
mod tests;
