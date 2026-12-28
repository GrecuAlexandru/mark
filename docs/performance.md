# Mark Local performance

A cached chat took **30.42 ms** to switch and a cached project took **36.09 ms**. A long transcript scrolled in **11.13 ms** per frame at the median and **13.82 ms** at p95. The slowest measured scroll frame took 20.06 ms. A 60 Hz display has about 16.7 ms per frame. Actual presentation depends on the compositor and display.

## Setup

Fedora Linux 44 KDE Plasma, Intel Core i5-11400H with 6 cores and 12 threads, 16 GB RAM. GPUI Kit 1.1.0, Cargo 1.101.0, locked release builds, ordinary laptop power policy, no CPU pinning. Measurements use deterministic local inputs and no paid prompts.

Run the suite three times on an idle system.

```sh
cargo test --locked --release --features ui-tests bench_ -- --ignored --nocapture --test-threads=1
```

Times are in milliseconds. Each table reports the median of three run medians and the median of three within-run p95 values. The [timing helper](../src/ui/bench.rs) sorts samples and takes the upper middle and the sample at index `floor(0.95 × n)`. Small groups therefore report the slowest sample as p95. First frames and memory readings are single observations per run. These figures describe a single machine. Differences of a few milliseconds can vary between runs.

## Long conversations

The original baseline is commit `8f05e13`. Both versions used the same [599-entry conversation](../src/ui/bench.rs) with Markdown, code, command output and child activity in a 1440 × 900 headless window.

| Workload | Earlier median | Release median | Earlier p95 | Release p95 |
| --- | ---: | ---: | ---: | ---: |
| Switch chat, 40 clicks | 30.93 | 30.42 | 33.73 | 33.26 |
| Apply one streamed update, 200 samples | 16.42 | 16.09 | 19.46 | 19.03 |
| Refresh live status, 120 samples | 6.84 | 7.09 | 9.78 | 12.24 |
| Type one character, 80 samples | 12.87 | 13.46 | 15.18 | 16.53 |
| Scroll, 160 frames | 11.25 | 11.13 | 14.09 | 13.82 |

The first transcript frame took 47.48 ms originally and 45.64 ms in this build. Resident memory grew by 10.0 MB and 9.4 MB respectively during the workload.

## Bursts, startup and project switching

The original code lacked these fixtures. The earlier column below uses the same [workflow benchmark](../src/ui/bench/workflow.rs) from an intermediate build before UI event coalescing. A burst enqueues 16 snapshots with 600 rows, dispatches one actual UI input, checks the worker-channel command and renders the resulting frame. There are 20 bursts per control per run. The two cached projects each hold a 599-entry transcript.

| Workload | Earlier median | Release median | Earlier p95 | Release p95 |
| --- | ---: | ---: | ---: | ---: |
| Fresh process to shell | 516.83 | 512.99 | 559.87 | 572.95 |
| Fresh process to first accepted input | 541.15 | 538.05 | 585.90 | 598.36 |
| Switch project, 40 clicks | 35.73 | 36.09 | 37.32 | 41.55 |
| 16 updates and typing | 103.41 | 25.35 | 115.00 | 27.71 |
| 16 updates and Stop | 119.68 | 40.90 | 128.97 | 47.85 |
| 16 updates and an approval decision | 115.29 | 40.42 | 121.31 | 42.76 |

Replacing redundant text snapshots within one pending batch cut median burst latency by 75% for typing, 66% for Stop and 65% for a decision. Permission changes, failures and control events retain their order.

The p95 switch times changed by -0.47 ms for chats and +4.23 ms for projects. Both stayed under the 100 ms target. Single streamed updates still crossed the 16.7 ms frame budget at p95. Idle CPU moved from 0.63% to 0.67% of one core. The sample is too short to establish a sustained change in power use.

Each run starts three new processes and leaves the OS file cache intact. The clock includes process launch, the test harness, GPUI initialization and a 1140 × 770 headless window. First input includes a simulated ready event and typing `Hello` through the draft channel. Desktop composition, account discovery, network, large repository startup and the separate database timings below are outside that measurement.

After 40 project switches the process held 223.3 MB RSS, a change of +0.0 MB since warm-up. The highest observed process peak was 226.1 MB. The median of the one-second idle samples was 0.67% of one logical core. Linux process CPU includes UI timers. Native desktop effects, provider polling and active workers can add load.

## Alternating the builds

A second check paired the earlier and final optimized test binaries four times for each UI workload. The earlier build ran first in pairs 1 and 4. The release ran first in pairs 2 and 3. Each pair used the same fixture and baseline as its table above. These extra measurements are independent of the three runs above.

The two median columns summarize each build's four medians. Paired change is the median of the four differences in milliseconds, calculated within each pair. A negative value means less time. The last column counts how often the release took less time.

| Workload | Earlier median | Release median | Paired change | Faster pairs |
| --- | ---: | ---: | ---: | ---: |
| Chat switch | 30.80 | 30.59 | -0.22 | 4/4 |
| Streamed update | 16.59 | 16.18 | -0.43 | 3/4 |
| Live status | 7.01 | 7.08 | +0.03 | 2/4 |
| One character | 13.06 | 13.06 | -0.13 | 2/4 |
| Scroll frame | 11.21 | 11.21 | -0.03 | 2/4 |
| First input | 541.53 | 536.54 | -4.46 | 3/4 |
| Project switch | 35.91 | 35.44 | -0.60 | 3/4 |
| Burst and typing | 103.98 | 24.80 | -79.69 | 4/4 |
| Burst and Stop | 121.25 | 40.10 | -81.25 | 4/4 |
| Burst and decision | 118.88 | 39.80 | -78.81 | 4/4 |

Typing, Stop and decisions under heavy output were faster in all four comparisons. Isolated keystrokes and live status updates varied in both directions. The original measurements above show a 0.59 ms increase for isolated typing, a 0.25 ms increase for live status and a 4.23 ms increase at p95 for project switching. The small sample and variability limit what can be inferred about these changes.

## From the worker to a busy client

The [worker benchmark](../src/worker/tests/local/pressure.rs) starts a separate offline stdio peer in a disposable checkout. A live command emits single-byte deltas while waiting for two permission decisions. The first is accepted. Mark then stops the turn or quits. Both sides use the same monotonic clock. The following times start at the desktop request channel, except for the first row which starts at the provider. They exclude screen rendering and human reaction time.

| Workload | Median | p95 |
| --- | ---: | ---: |
| Permission request to worker event | 5.02 | 5.93 |
| Decision to provider | 0.67 | 0.98 |
| Stop to provider | 0.62 | 0.67 |
| Quit to provider | 0.52 | 0.62 |
| Stop to paused checkpoint | 18.75 | 19.66 |
| Quit to worker return | 18.39 | 18.76 |

Each run includes 12 decisions, 6 stops and 6 quits. Across the three runs the fixture wrote 173,696 deltas. The worker preserved the output already shown before cancellation, including after reopening. Bytes still in the transport at cancellation can be discarded. No approval or automatic continuation survived restart.

## Restore and search

The [restore test](../src/engine/tests/startup.rs) reopens a database with 100 chats and 100,000 entries 21 times. It publishes lightweight metadata, loads the visible timeline, then visits the others. Ten cached conversations retained 6,000 entries after visiting all 100. Timings start at opening the engine with a known project and exclude the UI. The [index benchmark](../src/project/source/bench.rs) uses 1,536 Rust and TSX files with 18,432 declarations and checks that one edited file causes exactly one reparse. History tests use 1,800 stored records and exercise the real asynchronous SQLite reader.

| Workload | Median | p95 |
| --- | ---: | ---: |
| Publish all chat metadata | 5.55 | 6.32 |
| Open through first timeline | 7.36 | 8.18 |
| Open through ten timelines | 22.43 | 24.22 |
| Build a fresh symbol index | 91.60 | 99.27 |
| Warm file query | 3.01 | 3.49 |
| Warm symbol query | 4.01 | 4.45 |
| Edit one file and search again | 24.73 | 27.30 |
| Refresh to 25% and cancel | 4.42 | 6.08 |
| Search again after cancellation | 24.49 | 27.03 |
| Enter through 24 history hits | 21.93 | 29.32 |
| Enter through the oldest match | 33.58 | 35.97 |
| SQLite query and delivery for the oldest match | 14.13 | 16.65 |
| Oldest response through first result frame | 7.03 | 7.61 |

Including simulated typing, the full `oldest-marker` query took 114.40 ms. The test driver renders after every character. The typing portion alone took 81.06 ms. The most useful search latency for a submitted query is Enter through the first result frame.
