//! Complement the GPUI frame timings with a real worker and stdio peer.
//! Timings start at the same request channel used by the desktop.
use super::*;
use crate::ui::bench::{BATCH, report};

// Keep reading stdin while filling stdout. Blocking on stdout while the
// client shuts down would measure the fixture's deadlock timeout instead
// of the latency of the interrupt. Each write fits in Linux PIPE_BUF.
const STREAM: &str = r#"
import select,time
session(True)
start("Watch output")
for i in range(129):
    item("prior-"+str(i),"commandExecution",command="check "+str(i),status="completed",aggregatedOutput="ok")
event("item/started",item=dict(type="commandExecution",id="stream",command="watch",status="inProgress"))
def frame(ch):
    params=dict(threadId="main",turnId="first",itemId="stream",delta=ch)
    return (json.dumps(dict(method="item/commandExecution/outputDelta",params=params))+"\n").encode()
batch=b"".join(frame(ch) for ch in "0123456789abcdef")
assert len(batch)<=os.fpathconf(1,"PC_PIPE_BUF")
count=0
def burst():
    global count
    assert os.write(1,batch)==len(batch)
    count+=16
def ask(key):
    for _ in range(128): burst()
    before=count
    asked=time.monotonic_ns()
    send(id=key,method="item/commandExecution/requestApproval",
         params=dict(threadId="main",turnId="first",itemId=key,command="test "+key,cwd=os.getcwd()))
    # Keep both the traffic and the retained transcript bounded.
    while count-before<16384:
        incoming,ready,_=select.select([0],[1],[],10)
        if incoming: break
        assert ready
        burst()
    reply=read()
    received=time.monotonic_ns()
    return reply,[asked,received,before,count]
decision,a=ask("allow")
assert decision==dict(id="allow",result=dict(decision="accept"))
interrupt,b=ask("cancel")
assert interrupt["method"]=="turn/interrupt"
assert interrupt["params"]==dict(threadId="main",turnId="first")
(root/"timings").write_text(json.dumps(a+b))
"#;

// Python's time.monotonic_ns and Rust must use the same OS clock. The
// peer timestamps the actual decision and interrupt before writing its
// receipt, so file IO and polling delays never inflate those intervals.
fn tick() -> u64 {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: Linux writes one timespec to this initialized local value.
    assert_eq!(
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) },
        0
    );
    time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64
}

fn delivered(panel: &Panel) -> u64 {
    let line = panel
        .timeline
        .iter()
        .find(|line| line.key.ends_with("/stream"))
        .unwrap();
    assert_eq!(line.kind, "command");
    assert!(
        line.text
            .bytes()
            .zip(b"0123456789abcdef".iter().copied().cycle())
            .all(|(byte, expected)| byte == expected)
    );
    line.text.len() as u64
}

#[derive(Default)]
struct Measurements {
    prompt: Vec<Duration>,
    decision: Vec<Duration>,
    stop: Vec<Duration>,
    quit: Vec<Duration>,
    paused: Vec<Duration>,
    shutdown: Vec<Duration>,
    sent: u64,
    saved: u64,
    max_ahead: u64,
}

async fn sample(quit: bool, m: &mut Measurements) -> Result<()> {
    let fixture = Fixture::new()?;
    peer(&fixture, STREAM);
    let (mut worker, tx, rx) = fixture.start()?;
    let input = tokio::spawn(async move {
        tx.send(Request::Flow(
            0,
            Action::Create(Provider::Codex, "Watch output".into()),
        ))
        .unwrap();
        let first = until(&rx, |p| p.approval.is_some()).await;
        let offered = tick();
        let key = first.approval.as_ref().unwrap().0.clone();
        let accept = tick();
        tx.send(Request::Flow(0, Action::Decide(key.clone(), true)))
            .unwrap();
        let second = until(&rx, |p| p.approval.as_ref().is_some_and(|(k, _)| *k != key)).await;
        let cancel = tick();
        let settled = if quit {
            tx.send(Request::Quit).unwrap();
            None
        } else {
            tx.send(Request::Flow(0, Action::Stop)).unwrap();
            let paused = phase(&rx, Phase::Paused).await;
            let at = tick();
            tx.send(Request::Quit).unwrap();
            assert!(paused.approval.is_none() && paused.tickets.is_empty());
            Some((at, delivered(&paused)))
        };
        (
            offered,
            accept,
            cancel,
            settled,
            delivered(&first),
            delivered(&second),
        )
    });
    let (closed, (offered, accept, cancel, settled, first, second)) =
        timeout(Duration::from_secs(30), async {
            tokio::try_join!(
                async {
                    worker.run().await;
                    Ok::<_, tokio::task::JoinError>(tick())
                },
                input
            )
        })
        .await??;
    drop(worker);
    let [asked, allowed, prior, after, _, interrupted, latest, all]: [u64; 8] =
        serde_json::from_slice(&fs::read(fixture.dir.path().join("timings"))?)?;
    assert_eq!(log(&fixture), ["send Watch output"]);
    assert_eq!((first, second), (prior, latest));
    assert!(latest >= after + 2048 && prior >= 2048);
    let (_worker, _tx, events) = fixture.start()?;
    let restored = phase(&events, Phase::Paused).await;
    assert!(restored.approval.is_none() && restored.tickets.is_empty() && !restored.scheduled);
    let saved = delivered(&restored);
    assert!((second..=all).contains(&saved));
    m.prompt.push(Duration::from_nanos(offered - asked));
    m.decision.push(Duration::from_nanos(allowed - accept));
    if let Some((at, n)) = settled {
        assert_eq!(n, saved);
        m.stop.push(Duration::from_nanos(interrupted - cancel));
        m.paused.push(Duration::from_nanos(at - cancel));
    } else {
        m.quit.push(Duration::from_nanos(interrupted - cancel));
        m.shutdown.push(Duration::from_nanos(closed - cancel));
    }
    // This upper bound includes bytes in the pipe, active client, worker
    // queue and updates written while the control was travelling back.
    m.max_ahead = m.max_ahead.max(after - first).max(all - second);
    m.saved += saved;
    m.sent += all;
    Ok(())
}

#[test]
#[ignore = "prints timings with an offline provider"]
fn bench_worker_pressure() -> Result<()> {
    let _batch = BATCH.lock().unwrap();
    let mut m = Measurements::default();
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?
        .block_on(async {
            for n in 0..12 {
                sample(n % 2 == 1, &mut m).await?;
            }
            Ok::<_, anyhow::Error>(())
        })?;
    println!(
        "Worker · {} one-byte deltas sent · {} retained · at most {} deltas ahead of shown prompt through receipt",
        m.sent, m.saved, m.max_ahead
    );
    report("Permission to worker event", m.prompt);
    report("Decision to peer", m.decision);
    report("Stop to peer", m.stop);
    report("Quit to peer", m.quit);
    report("Stop to paused checkpoint", m.paused);
    report("Quit to worker return", m.shutdown);
    Ok(())
}
