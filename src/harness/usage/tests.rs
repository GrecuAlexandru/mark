use super::*;
use crate::meter::Metrics;
use std::sync::Mutex;

#[test]
fn low_percentages_do_not_hide_explicit_codex_restrictions() {
    let mut reply = json!({
        "ordinaryUsageAllowed":false,
        "rateLimits":{"primary":{"usedPercent":8,"windowDurationMins":300}}
    });
    let read = |reply: &Value| {
        let rows = codex_limits(reply);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].used_percent, Some(8.));
        crate::subscriptions::restriction(&rows[0])
    };
    assert_eq!(read(&reply), Some("Included usage unavailable"));
    reply["ordinaryUsageAllowed"] = Value::Null;
    assert_eq!(read(&reply), None);
    reply["rateLimits"]["rateLimitReachedType"] = json!("workspace_member_credits_depleted");
    assert_eq!(read(&reply), Some("Workspace credits depleted"));
    reply["rateLimits"]["spendControlReached"] = json!(true);
    assert_eq!(read(&reply), Some("Spend limit reached"));
}

fn collect(events: &Mutex<Vec<Usage>>) -> impl Fn(Signal) + '_ {
    move |signal| {
        if let Signal::Usage(sample) = signal {
            events.lock().unwrap().push(*sample);
        }
    }
}

#[test]
fn claude_partial_input_keeps_cache_corrections_and_structured_context() {
    let mut usage = Claude::default();
    let events = Mutex::default();
    let emit = collect(&events);
    let start = json!({"type":"stream_event","event":{
        "type":"message_start","message":{"id":"root","usage":{"input_tokens":10}}
    }});
    let block = json!({"type":"assistant","message":{
        "id":"root","usage":{"input_tokens":10,"cache_read_input_tokens":20}
    },"context_usage":{"total_tokens":130,"raw_max_tokens":2000}});
    let delta = json!({"type":"stream_event","event":{
        "type":"message_delta","usage":{"output_tokens":5,"cache_read_input_tokens":25}
    }});
    for frame in [&start, &block, &delta, &block] {
        usage.observe(frame, "sample", &emit);
    }
    let samples = events.lock().unwrap();
    assert_eq!(samples.len(), 3);
    assert_eq!(samples[1].input, Some(30));
    assert_eq!(samples[2].input, Some(35));
    assert_eq!(samples[2].cached_input, Some(25));
    assert_eq!(samples[2].total, Some(40));
    assert_eq!(samples[2].context_used, Some(130));
}

fn bucket(input: u64, output: u64, total: u64) -> Value {
    json!({"inputTokens":input, "outputTokens":output, "totalTokens":total,
           "cachedInputTokens":0, "cacheWriteInputTokens":0, "reasoningOutputTokens":0})
}

#[test]
fn synthetic_full_window_rebases_without_charging_even_after_restart() {
    // Both branches of TokenUsageInfo::fill_to_context_window, including a
    // thread whose cumulative spend already exceeds the model window.
    for (prior, synthetic_last) in [(400, 600), (2400, 0)] {
        let events = Mutex::default();
        let emit = collect(&events);
        let mut codex = Codex::default();
        codex.snapshot(
            &json!({
                "total":bucket(prior - 50, 50, prior), "last":bucket(100, 50, 150),
                "modelContextWindow":1000
            }),
            &emit,
        );
        let marker = json!({
            "total":bucket(0, 0, 1000), "last":bucket(0, 0, synthetic_last),
            "modelContextWindow":1000
        });
        codex.snapshot(&marker, &emit);
        codex.snapshot(&marker, &emit);
        codex.snapshot(
            &json!({
                "total":bucket(20, 10, 1030), "last":bucket(20, 10, 30),
                "modelContextWindow":1000
            }),
            &emit,
        );
        let updates = events.lock().unwrap();
        assert_eq!(updates.len(), 3);
        let mut meter = Metrics::default();
        let clock = meter.start(false);
        meter.report(&clock, &updates[0]);
        meter.report(&clock, &updates[1]);
        assert_eq!(meter.total.total, Some(prior));
        assert_eq!(meter.last.total, Some(prior));
        assert_eq!(meter.total.context_used, Some(1000));
        assert!(meter.total.context_estimated);
        let mut reopened: Metrics =
            serde_json::from_value(serde_json::to_value(&meter).unwrap()).unwrap();
        let resumed = reopened.start(true);
        assert!(reopened.context_stale);
        reopened.report(&resumed, &updates[2]);
        assert_eq!(reopened.last.total, Some(30));
        for _ in 0..2 {
            meter.report(&clock, &updates[2]);
        }
        assert_eq!(meter.last.total, Some(prior + 30));
        assert_eq!(meter.total, reopened.total);
        assert_eq!(meter.total.input, Some(prior - 30));
        assert_eq!(meter.total.output, Some(60));
        assert!(!meter.total.context_estimated);
    }
}

#[test]
fn compaction_retains_new_estimate_and_rejects_replayed_old_usage() {
    let mut codex = Codex::default();
    let events = Mutex::default();
    let emit = collect(&events);
    let mut usage = json!({
        "total":bucket(1800, 100, 1900), "last":bucket(800, 50, 850),
        "modelContextWindow":1000
    });
    codex.snapshot(&usage, &emit);
    codex.compacted("first", &emit);
    codex.snapshot(&usage, &emit);
    usage["last"] = bucket(0, 0, 120);
    codex.snapshot(&usage, &emit);
    codex.compacted("second", &emit);
    codex.compacted("second", &emit);
    let updates = events.lock().unwrap();
    assert_eq!(updates.len(), 4);
    let mut meter = Metrics::default();
    let clock = meter.start(false);
    meter.report(&clock, &updates[0]);
    meter.report(&clock, &updates[1]);
    assert!(meter.context_stale);
    meter.report(&clock, &updates[2]);
    meter.report(&clock, &updates[3]);
    assert!(!meter.context_stale);
    assert!(meter.total.context_estimated);
    assert_eq!(meter.total.context_used, Some(120));
    assert_eq!(meter.total.compactions, Some(2));
    assert_eq!(meter.total.total, Some(1900));
    assert_eq!(meter.total.output, Some(100));
}

#[test]
fn claude_compaction_estimate_never_bills_or_replaces_a_newer_measurement() {
    let events = Mutex::default();
    let emit = collect(&events);
    let mut usage = Claude::default();
    let before = json!({"type":"assistant","message":{"id":"a","usage":{"input_tokens":197000}},
        "context_usage":{"total_tokens":198068,"raw_max_tokens":200000}});
    let marker = json!({"type":"system","subtype":"compact_boundary","uuid":"first",
        "compact_metadata":{"pre_tokens":198068,"post_tokens":1094}});
    let measured = json!({"type":"stream_event","event":{
        "type":"message_start","message":{"id":"b","usage":{"input_tokens":1210}}
    }});
    let next = json!({"type":"system","subtype":"compact_boundary","uuid":"second",
        "compact_metadata":{"post_tokens":500}});
    let report =
        json!({"type":"assistant","message":{"id":"c"},"context_usage":{"total_tokens":600}});
    let missing = json!({"type":"system","subtype":"compact_boundary","uuid":"third"});
    for frame in [
        &before, &marker, &marker, &measured, &marker, &next, &report, &missing,
    ] {
        usage.observe(frame, "sample", &emit);
    }
    let frames = events.lock().unwrap();
    assert_eq!(frames.len(), 6);
    let mut meter = Metrics::default();
    let clock = meter.start(false);
    for (frame, (expected, estimated, input)) in frames.iter().zip([
        (Some(198068), false, 197000),
        (Some(1094), true, 197000),
        (Some(1210), false, 198210),
        (Some(500), true, 198210),
        (Some(600), false, 198210),
        (None, false, 198210),
    ]) {
        meter.report(&clock, frame);
        assert_eq!(meter.last.context_used, expected);
        assert_eq!(meter.last.context_estimated, estimated);
        assert_eq!(meter.total.input, Some(input));
        assert_eq!(meter.total.context_limit, Some(200000));
        assert!(meter.total.total.is_none());
    }
    assert!(meter.context_stale);
    assert_eq!(meter.total.compactions, Some(3));
}
