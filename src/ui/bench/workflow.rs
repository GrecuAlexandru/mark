//! Exercise the real Desk, workspace switcher and history reader. Only the
//! producer of the live snapshots and the receiver of commands are simulated.
//! Run in a separate test process from unrelated tests for meaningful RSS.
use super::{BATCH, Desk, Event, Line, Panel, Phase, Project, Provider, configure, lines, report};
use crate::{
    engine::Engine, flow::Action, project::Profile, projects::Entry, ui::workspace::Workspace,
    worker::Request,
};
use gpui::{AppContext, HeadlessAppContext, px, size, test::TestWindowExt};
use rusqlite::{Connection, params};
use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};
use uuid::Uuid;

const CHILD: &str = "MARK_BENCH_COLD_CHILD";

fn app() -> HeadlessAppContext {
    let mut cx = HeadlessAppContext::with_platform(
        gpui::platform::current_platform(true).text_system(),
        Arc::new(crate::icons::MarkAssets),
        gpui::platform::current_headless_renderer,
    );
    cx.update(|cx| {
        gpui::init(cx);
        configure(cx);
    });
    cx
}

fn fixture(root: &Path) -> Project {
    let mut p = Project::demo();
    p.items.clear();
    p.profile = Some(Profile {
        name: root.file_name().unwrap().to_string_lossy().into(),
        root: root.into(),
        ..Default::default()
    });
    assert_eq!(p.push_chat(format!("@chat-{}", Uuid::new_v4())).unwrap(), 0);
    p
}

fn ready() -> Event {
    Event::Workspace {
        briefs: Default::default(),
        pinned: Default::default(),
    }
}

#[test]
fn history_replaces_pending_queries_and_scrolls_each_page_from_the_top() {
    use crate::flow::Page;
    use gpui::{ScrollDelta, point};

    let mut cx = app();
    let (tx, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let (events, rx) = async_channel::unbounded();
    let project = fixture(Path::new("/fixture/studio"));
    let panel = Panel {
        phase: Phase::Ready,
        provider: Some(Provider::Codex),
        timeline: lines(1, "current").into(),
        can_resume: true,
        ..Default::default()
    };
    events.try_send(ready()).unwrap();
    events.try_send(Event::flow(0, panel)).unwrap();
    let handle = cx
        .open_window(size(px(1040.), px(570.)), |window, cx| {
            let desk = cx.new(|cx| Desk::new(project, 0, 0, tx, rx, window, cx));
            cx.new(|cx| gpui::base::Root::new(desk, window, cx))
        })
        .unwrap();
    cx.run_until_parked();
    while requests.try_recv().is_ok() {}
    cx.update_window(handle.into(), |_, w, cx| {
        w.press("ctrl-f", cx);
        w.input("test", cx);
        w.press("enter", cx);
        w.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let Ok(Request::Search(0, first, initial, i64::MAX)) = requests.try_recv() else {
        panic!("Missing opening page");
    };
    let Ok(Request::Search(0, token, query, i64::MAX)) = requests.try_recv() else {
        panic!("New search was ignored while the first page was loading");
    };
    assert!(initial.is_empty() && query == "test" && first != token);
    assert!(
        requests.try_recv().is_err(),
        "Repeated Enter restarted the pending search"
    );

    let page = |prefix, older| Page {
        entries: (0..24)
            .map(|i| {
                Arc::new(Line {
                    key: format!("{prefix}-{i}"),
                    kind: "command".into(),
                    title: "cargo test".into(),
                    text: "test passed".into(),
                    ..Default::default()
                })
            })
            .collect(),
        older,
    };
    events
        .try_send(Event::Results(token, Ok(page("hit", Some(42)))))
        .unwrap();
    events
        .try_send(Event::Results(first, Ok(Page::default())))
        .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| {
        w.render_frame(cx);
        assert!(w.try_find("quote-hit-0").is_some());
        assert!(w.try_find("quote-hit-23").is_none());
        // ListState starts with estimated heights. Scroll across actual
        // layouts, allowing longer rows to extend the range as they appear.
        for _ in 0..10 {
            if w.try_find("quote-hit-23").is_some() {
                break;
            }
            w.scroll(
                "history-results",
                ScrollDelta::Pixels(point(px(0.), px(-400.))),
                cx,
            );
        }
        assert!(
            w.try_find("quote-hit-23").is_some(),
            "Rendered hits after scrolling: {:?}",
            (0..24)
                .filter(|i| w.try_find(format!("quote-hit-{i}")).is_some())
                .collect::<Vec<_>>()
        );
        w.click("older", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let Ok(Request::Search(0, next, query, 42)) = requests.try_recv() else {
        panic!("Missing next page");
    };
    assert_eq!(query, "test");
    events
        .try_send(Event::Results(next, Ok(page("older", None))))
        .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| {
        w.render_frame(cx);
        assert!(w.try_find("quote-older-0").is_some());
        assert!(w.try_find("quote-older-23").is_none());
    })
    .unwrap();
}

// The harness can prefix stdout with the test name. Flush each sentinel for
// the parent, which times from before spawn using one monotonic clock.
fn cold_child() {
    let mut cx = app();
    let (tx, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let (events, rx) = async_channel::unbounded();
    let project = fixture(Path::new("/fixture/studio"));
    let handle = cx
        .open_window(size(px(1140.), px(770.)), |window, cx| {
            let desk = cx.new(|cx| Desk::new(project, 0, 0, tx, rx, window, cx));
            let space =
                cx.new(|cx| Workspace::new(desk, None, Default::default(), true, window, cx));
            cx.new(|cx| gpui::base::Root::new(space, window, cx))
        })
        .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| w.render_frame(cx))
        .unwrap();
    println!("MARK_SHELL_RENDERED");
    std::io::stdout().flush().unwrap();
    events.try_send(ready()).unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| {
        w.render_frame(cx);
        w.press("ctrl-l", cx);
        w.input("Hello", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, w, cx| w.render_frame(cx))
        .unwrap();
    let mut accepted = false;
    while let Ok(request) = requests.try_recv() {
        accepted |= matches!(request, Request::Brief(0, ref text) if text == "Hello");
        assert!(!matches!(
            request,
            Request::Flow(..) | Request::ModelFlow(..)
        ));
    }
    assert!(
        accepted,
        "First input never reached the local draft channel"
    );
    println!("MARK_INPUT_ACCEPTED");
    std::io::stdout().flush().unwrap();
}

fn cold() {
    let mut shell = Vec::new();
    let mut input = Vec::new();
    for _ in 0..3 {
        let start = Instant::now();
        let mut child = Command::new(crate::tests::TEST_BINARY)
            .args([
                "--exact",
                "ui::bench::workflow::bench_workflow",
                "--ignored",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        for line in BufReader::new(child.stdout.take().unwrap()).lines() {
            let line = line.unwrap();
            if line.ends_with("MARK_SHELL_RENDERED") {
                shell.push(start.elapsed());
            }
            if line.ends_with("MARK_INPUT_ACCEPTED") {
                input.push(start.elapsed());
            }
        }
        assert!(child.wait().unwrap().success());
    }
    assert_eq!((shell.len(), input.len()), (3, 3));
    report("cold shell (fresh process)", shell);
    report("cold through first input", input);
}

fn memory(label: &str) -> f64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let kib = status
        .lines()
        .find_map(|line| line.strip_prefix(label))
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse::<f64>()
        .unwrap();
    kib * 1024. / 1e6
}

fn cpu() -> Duration {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: Linux writes one timespec to this initialized local value.
    let status = unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut ts) };
    assert_eq!(status, 0);
    Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32)
}

// Seed outside timed sections. The rare match is intentionally absent from
// the active window of 600 entries. Search must visit the saved transcript.
fn history(project: &Project, dir: &Path) -> (Engine, async_channel::Receiver<Event>) {
    let open = || {
        let (tx, _) = tokio::sync::mpsc::unbounded_channel();
        let (events, rx) = async_channel::unbounded();
        (
            Engine::at(project.clone(), tx, events, dir.into()).unwrap(),
            rx,
        )
    };
    drop(open());
    let mut db = Connection::open(dir.join("tasks.sqlite3")).unwrap();
    let tx = db.transaction().unwrap();
    let key = Uuid::new_v4().to_string();
    let body = serde_json::json!({
        "key": key, "phase": Phase::Ready, "local": true, "status": "Ready",
        "objective": "Saved conversation", "provider":Provider::Codex,
        "versions": [], "text":"", "model":"", "effort":""
    });
    tx.execute(
        "INSERT INTO tasks(slug,body) VALUES(?,?)",
        params![project.items[0].slug, body.to_string()],
    )
    .unwrap();
    {
        let mut insert = tx
            .prepare("INSERT INTO transcript(task,entry,body) VALUES(?,?,?)")
            .unwrap();
        for (i, mut line) in lines(1800, "archive").into_iter().enumerate() {
            if i == 0 {
                line.text.push_str(" oldest-marker");
            }
            insert
                .execute(params![
                    key,
                    line.key,
                    serde_json::to_string(&line).unwrap()
                ])
                .unwrap();
        }
    }
    tx.commit().unwrap();
    drop(db);
    let (engine, rx) = open();
    while rx.try_recv().is_ok() {}
    (engine, rx)
}

#[test]
#[ignore = "prints timings"]
fn bench_workflow() {
    let _batch = BATCH.lock().unwrap();
    if std::env::var_os(CHILD).is_some() {
        cold_child();
        return;
    }
    cold();
    let tmp = tempfile::tempdir().unwrap();
    let [a, b] = ["Studio", "Atlas"].map(|name| {
        let root = tmp.path().join(name);
        std::fs::create_dir(&root).unwrap();
        fixture(&root)
    });
    crate::tests::init(&a.profile.as_ref().unwrap().root).unwrap();
    let (engine, pages) = history(&a, &tmp.path().join("state"));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let [first, second] = [&a, &b].map(|p| Entry::from_project(p, None).unwrap());
    let (tx, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let (tx_b, _other_requests) = tokio::sync::mpsc::unbounded_channel();
    let (events, rx) = async_channel::unbounded();
    let (other, rx_b) = async_channel::unbounded();
    let make_panel = |name: &str| Panel {
        phase: Phase::Ready,
        provider: Some(Provider::Codex),
        agent: "Codex".into(),
        chat_title: Some(name.into()),
        timeline: lines(599, name).into(),
        can_resume: true,
        ..Default::default()
    };
    let mut panel = make_panel("Studio");
    for (channel, state) in [(&events, panel.clone()), (&other, make_panel("Atlas"))] {
        channel.try_send(ready()).unwrap();
        channel.try_send(Event::flow(0, state)).unwrap();
    }
    let mut cx = app();
    let mut desks = None;
    let handle = cx
        .open_window(size(px(1440.), px(900.)), |window, cx| {
            let studio = cx.new(|cx| Desk::new(a, 0, 0, tx, rx, window, cx));
            let atlas = cx.new(|cx| Desk::new(b, 0, 0, tx_b, rx_b, window, cx));
            desks = Some([studio.clone(), atlas.clone()]);
            let space = cx.new(|cx| {
                let mut workspace =
                    Workspace::new(studio, None, Default::default(), true, window, cx);
                let host = cx.weak_entity();
                atlas.update(cx, |desk, _| {
                    desk.front = false;
                    desk.space = Some(host);
                });
                workspace.stage_loaded(first, second, atlas);
                workspace
            });
            cx.new(|cx| gpui::base::Root::new(space, window, cx))
        })
        .unwrap();
    let desks = desks.unwrap();
    let frame = |cx: &mut HeadlessAppContext| {
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, cx| w.render_frame(cx))
            .unwrap();
    };
    frame(&mut cx);
    let switch = |cx: &mut HeadlessAppContext, target: usize| {
        cx.update_window(handle.into(), |_, w, cx| w.click(("project", target), cx))
            .unwrap();
        frame(cx);
        cx.update(|cx| {
            assert!(desks[target].read(cx).front);
            assert!(!desks[1 - target].read(cx).front);
        });
    };
    switch(&mut cx, 1);
    switch(&mut cx, 0);
    let rss = memory("VmRSS:");
    let mut switches = Vec::new();
    for n in 0..40 {
        let start = Instant::now();
        switch(&mut cx, 1 - n % 2);
        switches.push(start.elapsed());
    }
    report("switch cached project", switches);
    let after = memory("VmRSS:");
    println!(
        "RSS after 40 switches         {after:.1} MB ({:+.1} MB)",
        after - rss
    );

    // Advance GPUI's deterministic clock too, so scheduled UI timers run.
    // No synthetic render requests are issued in this window.
    let start = Instant::now();
    let initial_cpu = cpu();
    for _ in 0..20 {
        std::thread::sleep(Duration::from_millis(50));
        cx.advance_clock(Duration::from_millis(50));
        cx.run_until_parked();
    }
    let used = (cpu() - initial_cpu).as_secs_f64();
    let elapsed = start.elapsed().as_secs_f64();
    println!(
        "idle process CPU              {:.2}% of one core over {elapsed:.2} s",
        100. * used / elapsed
    );

    while let Ok(request) = requests.try_recv() {
        assert!(!matches!(
            request,
            Request::Flow(..) | Request::ModelFlow(..)
        ));
    }
    let mut page_time = Vec::new();
    let mut rare_time = Vec::new();
    let mut hits_time = Vec::new();
    let mut rare_input = Vec::new();
    let mut rare_enter = Vec::new();
    let mut rare_display = Vec::new();
    let mut hits_enter = Vec::new();
    // TestWindowExt::input draws a frame for every character, while the
    // previous page is still visible. Keep these full interaction samples
    // comparable, and time Enter through the first result frame separately.
    for q in std::iter::once("").chain(["test", "oldest-marker"].into_iter().cycle().take(24)) {
        let start = Instant::now();
        let enter = cx
            .update_window(handle.into(), |_, w, cx| {
                if q.is_empty() {
                    w.press("ctrl-f", cx);
                    start
                } else {
                    w.press("ctrl-a", cx);
                    w.input(q, cx);
                    let enter = Instant::now();
                    w.press("enter", cx);
                    enter
                }
            })
            .unwrap();
        cx.run_until_parked();
        let Ok(Request::Search(0, token, query, before)) = requests.try_recv() else {
            panic!("History field did not submit the search");
        };
        assert_eq!(query, q);
        let begin_read = Instant::now();
        let response = runtime.block_on(async {
            engine.search(0, token, query, before).unwrap();
            tokio::time::timeout(Duration::from_secs(5), pages.recv())
                .await
                .unwrap()
                .unwrap()
        });
        let Event::Results(id, Ok(page)) = &response else {
            panic!("History read failed")
        };
        assert_eq!(*id, token);
        if q == "oldest-marker" {
            assert_eq!(page.entries.len(), 1);
            assert_eq!(page.entries[0].key, "archive-0");
        } else {
            assert_eq!(page.entries.len(), 24);
        }
        let received = Instant::now();
        events.try_send(response).unwrap();
        frame(&mut cx);
        let displayed = Instant::now();
        if q == "test" {
            hits_time.push(displayed - start);
            hits_enter.push(displayed - enter);
        }
        if q == "oldest-marker" {
            rare_time.push(displayed - start);
            page_time.push(received - begin_read);
            rare_input.push(enter - start);
            rare_enter.push(displayed - enter);
            rare_display.push(displayed - received);
        }
    }
    report("SQLite oldest match", page_time);
    report("search to 24 hits", hits_time);
    report("search to oldest match", rare_time);
    report("Enter to 24 hits", hits_enter);
    report("oldest query typing", rare_input);
    report("Enter to oldest match", rare_enter);
    report("oldest response to frame", rare_display);
    cx.update_window(handle.into(), |_, w, cx| w.press("escape", cx))
        .unwrap();

    panel.phase = Phase::Running;
    panel.can_resume = false;
    panel.can_steer = true;
    panel.timeline.push(Arc::new(Line {
        key: "live".into(),
        kind: "assistant".into(),
        title: "Codex".into(),
        status: "streaming".into(),
        ..Default::default()
    }));
    events.try_send(Event::flow(0, panel.clone())).unwrap();
    frame(&mut cx);
    cx.update_window(handle.into(), |_, w, cx| w.press("ctrl-l", cx))
        .unwrap();

    // Queue real snapshots sharing all unchanged rows. Send each input before
    // draining the queue. Check both the command and the final text, so a
    // dropped snapshot or a lost click can never appear as an improvement.
    for action in ["typing", "stop", "decision"] {
        let mut samples = Vec::new();
        for n in 0..20 {
            let ticket = format!("permission-{n}");
            if action == "decision" {
                panel.approval = Some((ticket.clone(), "Read local test output?".into()));
                panel.tickets = vec![(String::new(), ticket.clone())];
                events.try_send(Event::flow(0, panel.clone())).unwrap();
                frame(&mut cx);
            }
            let start = Instant::now();
            for chunk in 0..16 {
                let current = Arc::make_mut(panel.timeline.last_mut().unwrap());
                current.text =
                    format!("Comparing results for **{action}**. Batch {n} · update {chunk}");
                events.try_send(Event::flow(0, panel.clone())).unwrap();
            }
            cx.update_window(handle.into(), |_, w, cx| match action {
                "typing" => w.input("x", cx),
                "stop" => w.click("stop-agent", cx),
                _ => w.click(if n % 2 == 0 { "approve" } else { "deny" }, cx),
            })
            .unwrap();
            frame(&mut cx);
            let elapsed = start.elapsed();
            let request = requests
                .try_recv()
                .expect("Control must reach the worker channel");
            let accepted = match (action, request) {
                ("typing", Request::Reply(0, text)) => text == "x".repeat(n + 1),
                ("stop", Request::Flow(0, Action::Stop)) => true,
                ("decision", Request::Flow(0, Action::Decide(id, allow))) => {
                    id == ticket && allow == (n % 2 == 0)
                }
                _ => false,
            };
            assert!(
                accepted && requests.is_empty(),
                "Unexpected or duplicate {action} command"
            );
            cx.update(|cx| {
                let actual = &desks[0].read(cx).agents.panels[&0].timeline;
                assert_eq!(
                    actual.last().unwrap().text,
                    panel.timeline.last().unwrap().text
                );
            });
            samples.push(elapsed);
        }
        report(&format!("16 updates + {action}"), samples);
    }
    println!("process peak RSS              {:.1} MB", memory("VmHWM:"));
}
