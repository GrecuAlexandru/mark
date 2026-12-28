//! Timings for a long conversation. Ignored by default. Run with
//! `cargo test --release --features ui-tests bench_ -- --ignored --nocapture`.
use super::{Arc, Desk, Event, Panel, Phase, Project, Provider, configure};
use crate::flow::{Choice, Line};
use gpui::test::TestWindowExt;
use gpui::{
    AppContext, Entity, HeadlessAppContext, PlatformInput, ScrollDelta, ScrollEvent, point, px,
    size,
};
use std::time::{Duration, Instant};

// Keep benchmark batches from measuring each other's CPU and allocator traffic
// even if the caller omits --test-threads=1.
pub(crate) static BATCH: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[path = "bench/workflow.rs"]
mod workflow;

fn lines(count: usize, salt: &str) -> Vec<Line> {
    let output = (0..60)
        .map(|n| format!("test suite::case_{n:03} ... ok"))
        .collect::<Vec<_>>()
        .join("\n");
    (0..count)
        .map(|n| {
            let line = |kind: &str, title: String, text: String| Line {
                key: format!("{salt}-{n}"),
                kind: kind.into(),
                title,
                text,
                status: "done · 1.2s".into(),
                ..Default::default()
            };
            match n % 12 {
                0 => line("user", "You".into(), format!("Check step {n} and explain what changed.")),
                1 | 7 => line(
                    "assistant",
                    "Codex".into(),
                    format!("I’ll check **step {n}** first.\n\n- Read `src/menu_{n}.ts`\n- Compare the focus order\n\n```ts\nexport function step{n}(items: string[]) {{\n  return items.filter(Boolean).map((item) => item.trim());\n}}\n```\n\nThe result matches the previous run."),
                ),
                2 | 3 => line("file", format!("Read src/file_{n}.ts"), output.clone()),
                4 => line("reasoning", "Reasoning summary".into(), format!("Comparing step {n} with the previous result")),
                5 | 8 => line("command", format!("pnpm test step-{n}"), output.clone()),
                6 => line("command", format!("rg -n step_{n} src"), output.clone()),
                9 => line("file", format!("Edit src/file_{n}.ts"), output.clone()),
                _ => Line { agent: "Aster".into(), ..line("command", format!("pnpm lint {n}"), output.clone()) },
            }
        })
        .collect()
}

pub(crate) fn report(name: &str, mut samples: Vec<Duration>) {
    samples.sort();
    let ms = |d: Duration| d.as_secs_f64() * 1e3;
    println!(
        "{name:<28} median {:>7.2} ms   p95 {:>7.2} ms   max {:>7.2} ms   n={}",
        ms(samples[samples.len() / 2]),
        ms(samples[samples.len() * 95 / 100]),
        ms(*samples.last().unwrap()),
        samples.len()
    );
}

fn resident() -> f64 {
    let stat = std::fs::read_to_string("/proc/self/statm").unwrap();
    stat.split(' ').nth(1).unwrap().parse::<f64>().unwrap() * 4096. / 1e6
}

#[test]
#[ignore = "prints timings"]
fn bench_long_conversation() {
    let _batch = BATCH.lock().unwrap();
    let mut cx = HeadlessAppContext::with_platform(
        gpui::platform::current_platform(true).text_system(),
        Arc::new(crate::icons::MarkAssets),
        gpui::platform::current_headless_renderer,
    );
    cx.update(|cx| {
        gpui::init(cx);
        configure(cx);
    });
    let dir = tempfile::tempdir().unwrap();
    let mut project = Project::demo();
    project.profile = Some(crate::project::Profile {
        name: "Studio".into(),
        root: dir.path().into(),
        ..Default::default()
    });
    let first = project
        .push_chat(format!("@chat-{}", uuid::Uuid::new_v4()))
        .unwrap();
    let second = project
        .push_chat(format!("@chat-{}", uuid::Uuid::new_v4()))
        .unwrap();
    let (tx, _requests) = tokio::sync::mpsc::unbounded_channel();
    let (events, rx) = async_channel::unbounded();
    events
        .try_send(Event::Workspace {
            briefs: Default::default(),
            pinned: Default::default(),
        })
        .unwrap();
    let panel = |salt: &str, phase| Panel {
        phase,
        provider: Some(Provider::Codex),
        agent: "Codex · Astra · high".into(),
        choice: Some(Choice {
            login: None,
            provider: Provider::Codex,
            model: "gpt-6.2-astra".into(),
            effort: "high".into(),
        }),
        chat_title: Some(format!("Conversation {salt}")),
        can_steer: phase == Phase::Running,
        can_resume: phase == Phase::Ready,
        timeline: lines(599, salt).into(),
        ..Default::default()
    };
    let mut view: Option<Entity<Desk>> = None;
    let handle = cx
        .open_window(size(px(1440.), px(900.)), |window, cx| {
            let desk = cx.new(|cx| Desk::new(project, second, 0, tx, rx, window, cx));
            view = Some(desk.clone());
            cx.new(|cx| gpui::base::Root::new(desk, window, cx))
        })
        .unwrap();
    let frame = |cx: &mut HeadlessAppContext| {
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
            .unwrap();
    };
    frame(&mut cx);
    let before = resident();
    let start = Instant::now();
    events
        .try_send(Event::flow(second, panel("b", Phase::Ready)))
        .unwrap();
    frame(&mut cx);
    println!(
        "first frame of 599 entries   {:>14.2} ms",
        start.elapsed().as_secs_f64() * 1e3
    );
    events
        .try_send(Event::flow(first, panel("a", Phase::Running)))
        .unwrap();
    frame(&mut cx);

    let mut switches = Vec::new();
    for n in 0..40 {
        let target = if n % 2 == 0 { first } else { second };
        let start = Instant::now();
        cx.update_window(handle.into(), |_, window, cx| {
            window.click(("chat-thread", target), cx)
        })
        .unwrap();
        frame(&mut cx);
        switches.push(start.elapsed());
    }
    report("switch conversation", switches);
    cx.update_window(handle.into(), |_, window, cx| {
        window.click(("chat-thread", first), cx)
    })
    .unwrap();
    frame(&mut cx);

    // The engine publishes a whole snapshot for every streamed frame.
    let mut master = panel("a", Phase::Running);
    let mut reply = String::from("Streaming the summary now.\n\n");
    let mut stream = Vec::new();
    for n in 0..200 {
        reply.push_str(&format!("Word{n} of a longer explanation, "));
        if n % 20 == 0 {
            reply.push_str("\n\n");
        }
        let mut all = lines(0, "x");
        all.push(Line {
            key: "live".into(),
            kind: "assistant".into(),
            title: "Codex".into(),
            text: reply.clone(),
            status: "streaming".into(),
            ..Default::default()
        });
        if n > 0 {
            master.timeline.pop();
        }
        master.timeline.extend(all.into_iter().map(Into::into));
        let start = Instant::now();
        events.try_send(Event::flow(first, master.clone())).unwrap();
        frame(&mut cx);
        stream.push(start.elapsed());
    }
    report("streamed update", stream);

    // While a turn runs, its label asks for up to twenty of these a second.
    let mut live = Vec::new();
    for _ in 0..120 {
        let start = Instant::now();
        cx.update(|cx| {
            view.as_ref()
                .unwrap()
                .read(cx)
                .panes
                .stream
                .clone()
                .update(cx, |_, cx| cx.notify())
        });
        frame(&mut cx);
        live.push(start.elapsed());
    }
    report("live label", live);

    let mut typing = Vec::new();
    cx.update_window(handle.into(), |_, window, cx| window.press("ctrl-l", cx))
        .unwrap();
    for _ in 0..80 {
        let start = Instant::now();
        cx.update_window(handle.into(), |_, window, cx| window.input("a", cx))
            .unwrap();
        frame(&mut cx);
        typing.push(start.elapsed());
    }
    report("typed character", typing);

    let mut scroll = Vec::new();
    for n in 0..160 {
        let start = Instant::now();
        cx.update_window(handle.into(), |_, window, cx| {
            window.dispatch_event(
                PlatformInput::Scroll(ScrollEvent {
                    position: point(px(860.), px(400.)),
                    delta: ScrollDelta::Pixels(point(px(0.), px(if n < 80 { 90. } else { -90. }))),
                    ..Default::default()
                }),
                cx,
            );
        })
        .unwrap();
        frame(&mut cx);
        scroll.push(start.elapsed());
    }
    report("scrolled frame", scroll);
    println!(
        "resident memory growth       {:>14.1} MB",
        resident() - before
    );
    drop(view);
}
