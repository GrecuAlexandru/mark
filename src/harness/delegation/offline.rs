//! A real Codex goal, including Astra's code-mode host and native tool
//! callbacks. Only inference and the two child executables are scripted.
use super::Access;
use crate::harness::*;
use std::sync::Mutex;
use tokio::sync::oneshot;

#[derive(Default)]
struct Record {
    events: Vec<Signal>,
    dispatches: HashSet<Uuid>,
    first: Option<oneshot::Sender<()>>,
    roots: usize,
    goals: usize,
}

impl Record {
    fn accept(&mut self, signal: Signal) {
        match signal {
            Signal::BeforeSend(receipt) => {
                self.roots += 1;
                receipt.send(()).unwrap();
            }
            Signal::GoalSlot(receipt) => {
                self.goals += 1;
                receipt.send(()).unwrap();
            }
            Signal::DelegateSend { dispatch, receipt } => {
                assert!(self.dispatches.insert(dispatch), "Repeated child dispatch");
                // Both children must get to the send boundary before either
                // is released. Serial execution cannot pass by being fast.
                if self.dispatches.len() == 1 {
                    self.first = Some(receipt);
                } else {
                    receipt.send(()).unwrap();
                    if let Some(first) = self.first.take() {
                        first.send(()).unwrap();
                    }
                }
            }
            event => self.events.push(event),
        }
    }
}

async fn exchange(pipe: &mut Pipe, turn: &mut Turn) -> Result<()> {
    codex::call(
        pipe,
        1,
        "initialize",
        json!({
            "clientInfo":{"name":"mark","title":"Mark","version":env!("CARGO_PKG_VERSION")},
            "capabilities":{"experimentalApi":true,"requestAttestation":false}
        }),
    )
    .await?;
    pipe.send(json!({"method":"initialized"})).await?;
    let (sender, mut controls) = mpsc::unbounded_channel();
    let record = Mutex::new(Record::default());
    let emit = |signal| {
        let mut record = record.lock().unwrap();
        if matches!(signal, Signal::DelegateSend { .. }) && record.dispatches.is_empty() {
            // Steer the coordinator while a specialist is still waiting
            // for permission to dispatch. The tool callbacks must survive.
            let turn = record
                .events
                .iter()
                .find_map(|s| match s {
                    Signal::GoalSteerable(id) => Some(id.clone()),
                    _ => None,
                })
                .expect("Missing steerable goal turn");
            sender
                .send(Control::SteerGoal {
                    turn,
                    text: "Summarize both reviews".into(),
                })
                .unwrap();
        }
        record.accept(signal);
    };
    codex::run(pipe, turn, &[], &emit, &mut controls).await?;
    assert!(controls.is_closed());
    let record = record.into_inner().unwrap();
    let events = &record.events;
    let answers: Vec<_> = events
        .iter()
        .filter_map(|s| match s {
            Signal::Answer(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        answers,
        ["Both specialists exchanged findings"],
        "{events:?}"
    );
    assert_eq!(
        (record.roots, record.goals, record.dispatches.len()),
        (1, 1, 4)
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, Signal::Status(s) if s == "Steering delivered"))
            .count(),
        1,
        "{events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, Signal::Approval(..) | Signal::Denied))
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, Signal::GoalTurn))
            .count(),
        1
    );
    // The test session reports cumulative totals of 20 then 40. Reviews
    // report independent 16-token results. Neither belongs in root usage.
    let delegates = events.iter().rev().find_map(|e| match e {
        Signal::DelegateUsage(u) => u.total,
        _ => None,
    });
    assert_eq!(delegates, Some(40 + 16 * 2));
    let root_usage = events.iter().rev().find_map(|e| match e {
        Signal::Usage(u) => u.total,
        _ => None,
    });
    // The coordinator requested the script, waited on its cell, and answered.
    // A steer arriving during the wait wakes the model for one extra request.
    assert!(matches!(root_usage, Some(570 | 760)), "{root_usage:?}");
    let sessions: Vec<_> = events
        .iter()
        .filter_map(|s| match s {
            Signal::Session(id) => Some(id),
            _ => None,
        })
        .collect();
    let [root] = sessions.as_slice() else {
        bail!("Only the coordinator should own a conversation")
    };
    let saved = codex::call(pipe, 91, "thread/goal/get", json!({"threadId":root})).await?;
    assert_eq!(saved["goal"]["status"], "paused");
    assert_eq!(saved["goal"]["objective"], "Exercise both specialists");

    // Reopen using Mark's real capability check before reading the native
    // transcript. This must not reactivate the goal or start a model turn.
    codex::call(pipe, 92, "thread/unsubscribe", json!({"threadId":root})).await?;
    turn.session = Some(root.to_string());
    assert_eq!(codex::start_thread(pipe, turn).await?, root.as_str());
    let history = codex::call(
        pipe,
        93,
        "thread/turns/list",
        json!({"threadId":root,"limit":2,"sortDirection":"desc","itemsView":"full"}),
    )
    .await?;
    let turns = history["data"].as_array().context("Missing native turns")?;
    assert_eq!(turns.len(), 1);
    let items = turns[0]["items"]
        .as_array()
        .context("Missing native items")?;
    assert_eq!(
        items
            .iter()
            .filter(|item| item["type"] == "userMessage"
                && item["content"][0]["text"] == "Summarize both reviews")
            .count(),
        1
    );
    let calls: Vec<_> = items
        .iter()
        .filter(|item| item["type"] == "dynamicToolCall")
        .map(|item| {
            assert_eq!(item["success"], true);
            item["tool"].as_str().unwrap()
        })
        .collect();
    assert_eq!(
        calls,
        [
            "mark_delegate",
            "mark_delegate",
            "mark_message",
            "mark_message"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn installed_codex_first_goal_parallel_specialists_and_two_way_followups() -> Result<()> {
    let Some(binary) = crate::harness::tests::standalone_client(Provider::Codex).await? else {
        return Ok(());
    };
    if !binary.with_file_name("codex-code-mode-host").is_file() {
        eprintln!("The offline Astra fixture needs the Codex code-mode host");
        return Ok(());
    }
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tools/verification");
    let temp = tempfile::tempdir_in("/tmp")?;
    let cwd = temp.path().canonicalize()?;
    fs::create_dir_all(cwd.join(".git/objects"))?;
    let mut turn = Turn {
        provider: Provider::Codex,
        prompt: String::new(),
        session: None,
        model: "gpt-6.2-astra".into(),
        effort: "high".into(),
        images: vec![],
        options: TurnOptions {
            checkout: Some(crate::project::Checkout::read(&cwd)?),
            dispatch_id: Some(Uuid::new_v4()),
            scripted_codex: true,
            delegation: Some(Access::fixture(fixtures.join("delegation-peer.py"))),
            fresh_goal: true,
            operation: NativeOperation::Goal {
                objective: "Exercise both specialists".into(),
                token_budget: 25_000,
                max_turns: 1,
            },
            ..Default::default()
        },
        cwd,
    };
    let mut command = Command::new("/usr/bin/python3");
    command
        .env_clear()
        .arg("-I")
        .arg(fixtures.join("codex-native.py"))
        .arg("--stdio")
        .arg(binary)
        .arg("--checkout")
        .arg(&turn.cwd)
        .args(["--delegation", "--full"]);
    let mut pipe = Pipe::spawn(&mut command)?;
    let result = timeout(Duration::from_secs(35), exchange(&mut pipe, &mut turn)).await;
    pipe.close().await;
    result.context("Offline delegation stalled")?
}
