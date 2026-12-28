# mark

<img src="assets/mark.svg" width="72" alt="Mark logo" />

A native Rust workspace for talking to coding agents, developing UI components and comparing revisions. The desktop uses GPUI Kit 1.1.0 and [Hugeicons Free](https://github.com/hugeicons) 4.5.1. The [MIT notice](assets/hugeicons/LICENSE.md) ships with the glyphs. Text uses Inter and Geist Mono, bundled in `assets/fonts` under their SIL Open Font licenses, so Mark looks the same on every machine. The bundled files have their TrueType hinting removed, which keeps 13 px text in proportion at a display scale of 1. Chromium handles live previews.

**Local only.** Codex, Claude Code, OpenCode and their native subagents work directly in your selected checkout on its current branch. They see uncommitted changes. Every edit appears immediately in your editor and Git diff. Concurrent tasks share files, so coordinate work on overlapping paths. Stopping, closing or archiving a conversation leaves edits in place. Commits, pushes and design approval stay with you.

**Full local permissions are the default.** Sending a coding request authorizes the client and its subagents to run commands, edit files and use the network without asking. Use trusted checkouts. Hover over **Local** to see the active policy. To review tool requests, set `ask_for_permissions = true` in the trusted profile’s `[agents]` section and restart Mark. The change applies to this project only. Read-only visual analysis, Git metadata protection, session ownership checks and confirmation for Undo still apply.

You can also compare changes, search a project or record component baselines without a provider account. Local execution describes where agents and tools run. Model inference still uses the selected provider. See [Codex Local protocol and ownership](docs/codex-local.md) for the tested versions, upstream implementation and limits.

## Try it

On a configured machine, run these from the repository root.

```sh
./run --demo
./run --demo --smoke
./run --doctor
./run --models
./run --usage
./run --help
```

The built-in mixer uses different style sheets and JavaScript dependencies for its two revisions. Move each slider one step to see 60% on A and 51% on B. Swap the panes and pin a note. **Prefer A** and **Prefer B** record local feedback only.

`--demo` opens review only. `--doctor` checks sign-in and model availability without sending a prompt. With a profile it also checks the configured effort, opens a disposable Codex thread to verify its sandbox and approval policy, and checks Claude's permission mode. It exits unsuccessfully if Codex or Claude Code is unavailable. OpenCode is checked when a profile names a model for it. You can still use any of them on its own.

## Connect your subscriptions

Mark works with a ChatGPT plan through `codex`, a Claude plan through `claude` and an OpenCode Go plan through `opencode`. Connect any of them from a new chat, the model menu or the account popover (**Ctrl+U**).

**Connect** starts the official client's own sign-in and opens its page in your browser. OpenCode shows a code to confirm there. Claude may show one to paste back. Mark follows the steps, offers to open the page again and loads the account's models when the sign-in succeeds. If the client is not installed yet, Mark shows its official install command to copy and continues as soon as it finds the program. Mark never installs anything itself.

The clients keep their own credentials. Mark does not read, copy or store them, only opens sign-in pages on each provider's own hosts, and leaves API keys and gateway settings out of the client's environment.

OpenCode needs version 2.3 or later. Its client can accept image attachments when it advertises support, though its catalog does not verify each model’s visual capabilities. Mark lists the models of the Go plan and OpenCode's free ones. Models billed by use are left out. If **Use balance** is on in your OpenCode console, the service can charge your balance after the plan's limits. Mark cannot read that setting, so check it there. Mark disables external OpenCode settings, skills, plugins and MCP and leaves project instructions to the client's own directory rules.

To switch accounts, use the official client's sign-in flow, then **Refresh** in **Ctrl+U**. Mark separates model lists, quota and session ownership by login when the client supplies an identity. A mismatch blocks reuse. Return to the original account or write an instruction and choose **New session**. A legacy or unverifiable session needs **Use once** each time. Check its history and account first. Mark stores an opaque fingerprint for matching, never a reusable credential.

## Projects and conversations

The sidebar holds projects, their conversations and each conversation’s agents. A configured component catalog sits below. Drag the sidebar’s edge to change its width, or the line between **Projects** and **Components** to share the height. Double-click either to reset it. Widths, collapsed sections and open folders are remembered across launches. The bottom of the sidebar names running jobs and requests for your attention elsewhere, only while they exist.

Run `./run` to open chat for the configured project. Use **Ctrl+O** or the **+** next to **Projects** to add a Git checkout with at least one commit. The same flow is available as `./run --project /absolute/path/to/repo`. Mark remembers folders and trusted profiles in `$XDG_STATE_HOME/mark/projects.json`. With no configured profile, it reopens the most recent available project or starts the built-in demo.

- **Ctrl+P** opens search over conversations, projects and commands. Combine words from a project and a title, move with the arrow keys, press Enter to open or Escape to exit. The button on a project row opens a fresh chat there. A **Draft** label identifies an unsent message.
- Double-click a conversation to rename it, or right-click for **Rename…** and **Archive…**. The name stays on this machine and never reaches an agent.
- Click a project name to switch. Expand a folder to browse saved chats without starting a worker for it. Right-click a closed project to remove it from the list. Its files and history stay on disk.
- Each open project keeps its editors and jobs while you switch. A dot beside a background project indicates running work or a decision. Closing Mark stops workers across projects and saves pending drafts.
- The active conversation expands into **Orchestrator** and the subagents reported by the provider. Select a row to isolate its messages, commands and tool output. Click the conversation title in the title bar to return to where you were reading. **Enter** targets the orchestrator even when a child is selected. **Send to child** appears only for a confirmed live Codex turn that accepts direct input. A separate child stop control targets that turn. Ask the orchestrator to wait for or resume children. Some clients supply only a status or final summary.
- Ordinary folders open with chat alone. Select **Open trusted profile…** to use an existing profile, or configure `mark.local.toml` in Mark's own directory. Profiles can set the greeting, input hint and a component catalog. A folder's own configuration files are never auto-loaded.

## Talk to an agent

Click the composer’s model name or press **Ctrl+M** while idle. The menu shows the list saved from the last launch, and Mark checks each account again in the background when that list is older than ten minutes. Models are grouped by account. Type to filter, move with Up and Down, change the advertised effort with Left and Right, and press Enter. **Esc** closes the menu. The line under the list describes the highlighted model, and **Text only** marks one without confirmed model-level screenshot support. An account that is not connected has one row that connects it.

The choice takes effect on your next send and the task remembers the model used. A new chat starts with your last pick, or with an account that works. Switching providers starts a separate session in the same local checkout. `./run --models` lists the same identifiers and capabilities without sending a prompt. Mark checks the model and effort again before each turn.

Run `./run --chat` with a configured project, or press **Ctrl+N** in the project window. Type a question or describe a change. **Enter** sends and **Shift+Enter** adds a line. Conversations have separate histories and share the project’s live files. Opening a chat or typing a draft does not contact a model.

- The **+** in an empty composer offers **Explore project**, **Plan a change** and **Review code**. Each puts editable text in the field. Inspect it before pressing Enter.
- **Steer** sends your message to the active Codex turn, including during goals and specialist work. Press **Enter** when the composer says “Enter steers now.” A message addressed to an expired turn never moves to the next turn. Check the conversation for delivery status.
- **Queue** saves a follow-up for after the goal finishes or an ordinary turn succeeds. Between goal turns Enter queues the message. Additional plain messages append to the same follow-up in order. A team command needs its own follow-up. Stopping, a blocked goal, denial or closing leaves the text unsent. Edit or remove it in the composer.
- **Stop** interrupts the lead and its specialists immediately. Typing “stop everything” sends an instruction to the lead and depends on when it reads the message. With interactive permissions enabled, requests identify the actor and each decision applies once.
- **Resume** continues a saved session. When delivery is uncertain, check the last activity and the local changes, then write a fresh instruction describing what to inspect. Mark can reconcile a Codex message ID against saved turns. It never uses the ID to retry an edit. **New session** starts fresh with the original objective on the same files.

- Activity reads as one line per step. Related reads, searches and edits share a line, such as **Explored 12 files, 3 searches**. A failed operation stays on its own line and shows the error beneath it. Open a command for its exact text, folder, output, exit status and reported duration. Long output opens at its end and can be expanded in full.
- While a turn runs, its last line says what the agent is doing, for how long, the tokens reported so far and how many subagents are working. It also says when the client is retrying a request. Longer pauses for thought stay in the conversation as **Thought for 12s**. The motion stops when the window is in the background or the desktop asks for reduced motion.
- Edits show the lines added and removed. Open one to read and copy its patch. A finished turn ends with its duration, changed files, model and tokens. Hover over your own message to see when you sent it.
- If a turn fails because an account is signed out, the message offers the sign-in.
- New output never moves what you are reading. The arrow above the composer returns to the latest activity.
- **Expand all activity** in the conversation menu opens every step. Commands and output have separate copy actions. Click a provider summary for the available detail. Mark omits raw thinking blocks and signatures. Selecting nested agents preserves their reading positions. A disconnected child can have an incomplete history.
- Press **Ctrl+F**, type a word or command, and press **Enter** to search the saved conversation locally. Leave the field blank to page through older activity. **Quote in reply** adds a quoted excerpt of up to 2,000 characters for editing. Each page contains at most 24 results. **Esc** returns to the conversation. The live view keeps up to 600 recent entries or about 2 MiB. Search also reaches older stored entries. Large outputs are clipped to about 96 KiB per entry or less if a client supplies a shorter excerpt.
- Conversations from the retired private-copy workflow remain available for inspection. Start a new local chat for new work. Old sessions and queued prompts never resume against the checkout. The previous working files remain in their original location.

## Attach files and pictures

Choose **+ → Attach files and images**, drag files into the composer, or paste a picture with **Ctrl+V**. You can also attach files in the goal editor. Remove an attachment from the draft before sending to leave it out. Uploading a file alone does not start a turn.

Pictures appear as thumbnails in drafts, goal fields and messages. Click a thumbnail or a saved desktop or mobile comparison to open the image. Scroll, pinch or use **+** and **−** to zoom. Drag to pan. Double-click to toggle actual size and fit, or use **1** for actual size, **0** for fit and **Esc** to return. Press Backspace just after a filename to remove that attachment before sending.

Mark copies the selection into its private local state, outside the checkout. Agents in that conversation can read the sent copies, including during follow-ups. They cannot change those copies. Changes to the original file after selection do not update a copy. Select it again to send a newer version. Stored copies can outlive the draft or conversation. Avoid uploading secrets.

For ordinary messages Mark includes inline PNG previews when the client supports them. The original files remain available through local paths, including for large images, text-only clients and native Codex goal objectives. A model needs vision support to interpret an image directly. Tool availability and file format determine which other files it can inspect. To involve a specialist, ask the lead to share the attachment in the assignment. A running Codex agent that accepts direct input can also receive files through steering.

## One prompt with a team

Start a **new Codex chat** with **Ctrl+N** and pick your lead with **Ctrl+M**. Use **+** in the composer or put the commands at the start of your message. The menu only edits the draft. Press Enter once.

```text
/goal /team Make the settings dialog usable with a keyboard and on a phone.
Have Astra Medium reproduce the focus bug and run regression tests.
Ask Opus 5.6 High for an independent design review. Pass its findings to the tester.
Fix the problems, verify both layouts and report the evidence and any gaps.
```

| Prefix | What you request |
| --- | --- |
| `/team` | Ask the lead to delegate testing to Astra Medium and design review to Opus 5.6 High. |
| `@astra-medium` or `@opus` | Ask for just that specialist. |
| `/team /views` or `@opus /views` | Have the lead build A first. Opus can inspect desktop and mobile views of each named catalog component and propose an alternative B. Requires a trusted profile. |
| `/goal` | Start a native Codex goal from this message. Combine it with a team prefix. Mark keeps working until the goal finishes, a blocker occurs or you stop it. Add a token limit only if desired, for example `/goal=250k`. |

The lead chooses when to call each specialist, can relay their reports in both directions and integrates their answers. Select an agent in the sidebar to check actual assignments, results and failures. Mark flags missing specialist reports even when the lead says it finished. The lead can ask follow-ups during the same run. Stop the lead to stop the whole team. There is no call count limit. Testing and design can run in parallel, with one active assignment per role. A new successful assignment replaces the previous session for that role. The lead can keep asking follow-up questions in the latest session.

The tester uses the lead's Astra version at Medium for Astra 6, 6.2 and 6.3, or Astra 6.2 Medium for another Codex lead. Both specialists can inspect the live checkout, run commands and edit project files on ordinary assignments. They share the project's permission settings and can read uncommitted changes. A review request asks Opus to give findings. To have Opus implement a change, assign it specific files and keep other agents off them. Git metadata stays protected and design approval stays with you.

If Claude rejects an assignment, Mark shows the reported error code and guidance when available. A confirmed API rejection leaves unrelated Opus reviews available. Mark discards unverified designs and refuses a repeat of the rejected brief for that component in the same run. A real model mismatch or uncertain delivery still stops further assignments to that provider for the run.

Mark starts a fresh Claude process for each Opus assignment. A follow-up includes the last three question and answer pairs for that reviewer. Ask for new views when the UI changes. `/views` authorizes Mark's own desktop and mobile captures of a catalog entry. It is independent of files and images you attach directly. Keep files stable during capture.

Roles apply to this send or the saved goal. An ordinary follow-up needs its own prefix to authorize another specialist. Existing chats created before team support need a fresh chat for delegation. Mark checks accounts, models and efforts before delivery. A missing specialist returns an error to the lead. `./run --doctor` with a configured profile checks tool registration and reports specialist availability without inference.

### Choose a component design

Use `/goal /team /views` in a trusted catalog project. Ask Astra to finish and register each component, then call Opus with the exact catalog slug. Mark snapshots Astra’s working version A, including uncommitted changes. During this comparison Opus can read the checkout and write a separate proposal. A stays in place. If Opus recommends A, the review can end with feedback alone. A missing proposal does not imply endorsement.

When Opus supplies a distinct B, open **Compare designs** above the chat composer. Choose **Compare** for a component to exercise both frozen versions in Chromium. The lead can continue independent work while choices are pending. Once project work stops, choose in Mark.

- **Keep A · Astra** records your decision without writing project files.
- **Keep B · Opus** shows the affected files and asks for confirmation. Mark only replaces existing UI source files that still match A. If those files, their permissions, branch, HEAD or Git index changed, ask for a fresh comparison. Unrelated working edits stay intact.

Choices survive restarts and the original comparisons remain available. Choosing a design does not commit, publish, run a new model turn or grant formal approval. Verify the integrated result after selecting B.

## Goals

For a long `/goal`, start with a clear outcome. Mark uses that heading for the native goal and keeps the complete instructions in a private, read-only file when the request would exceed Codex’s 4,000-character objective field. Reopening or compacting does not require pasting the brief again. The same 1 MB input limit as chat applies.

Use **Ctrl+G** in a conversation. Put a verifiable outcome on the first line and each milestone on a separate line. **No turn limit** and **No token limit** are the defaults. Usage is still measured and a long run can consume your available subscription quota. Click either control to choose a limit. The editor saves drafts locally. **Save goal** creates a paused checkpoint. Start the conversation first if needed, then choose **Run goal**.

- **Codex goal** asks the client to manage its own continuation. Mark verifies the saved thread, goal and budget before changing them. Replacing a finished native goal requires **Replace and run**. If the client lacks goal support, review the status before choosing **Use Mark checklist**.
- A **Mark checklist** asks the selected provider for one step at a time. Each step needs a verification report. A continuous checklist finishes once every step has evidence or your confirmation. Provider reports and your check marks stay separate. Add your own evidence with **Save checkpoint**. **Earlier goals** shows previous checkpoints in the conversation.
- **Pause goal** interrupts work. **Cancel…** asks for confirmation. Both leave files in place. After reopening, review the last checkpoint and choose **Resume goal** explicitly. A blocked step, denied permission, provider error or exhausted subscription can stop work. An unidentified session needs one-turn confirmation.
- **Continue without limits** removes the turn and token limits on an existing goal, including an exhausted one. Mark verifies the saved session and preserves usage. If you choose a token budget, missing usage can pause the run and late reports can overshoot the limit.

## Find project context

Open **Ctrl+P** and start with `@` for files or `#` for declarations. **Enter** inserts a relative path and a line number where available. **Shift+Enter** includes an excerpt of up to 12 numbered lines with a 2 KiB limit. Review the text before sending. Nearby instruction files are listed as paths from the project root to the selected directory. For Codex, `AGENTS.override.md` takes precedence over `AGENTS.md` in the same directory. The official client decides which instructions to load.

Search indexes names and locations on demand. It follows ignores and skips symlinks, binary data, known sensitive paths and generated trees. File changes update the local index. Selection rechecks the checkout, ignore rules and file identity. The cache holds up to three projects. A scan is bounded at 25,000 files, 80,000 symbols, 128 MiB of input and 512 KiB per file. [Declaration patterns](src/project/symbols.rs) cover Rust, JavaScript and TypeScript including JSX, Vue and Svelte, Python, Go, Ruby, C-family languages, Java, Kotlin, Scala, Swift, PHP, shell, CSS, Markdown and TOML. Unusual syntax and dynamically generated names can be missed.

## Local changes and selective undo

Press **Ctrl+Shift+G** to see the branch and review **Staged**, **Unstaged** and untracked paths. **This turn** compares the current checkout with a saved starting point. That comparison includes your changes and concurrent work. The last 32 checkpoints share a 96 MiB storage budget. Large or unsupported files may have status only.

**Undo this edit…** appears for a verifiable file change. Review the entire edit that will be reversed and choose **Confirm undo**. Mark checks the original content, successful Codex `fileChange` records, current files and Git state again. It restores the pre-turn working file, including prior unstaged edits, and leaves the index alone. Exact creates, moves and deletions can qualify. Unattributed shell edits, mixed authorship, unsupported files and newer saves can prevent undo. Finish running jobs and close comparisons before confirming. Reopen Local changes after resolving any conflict. Keep an independent backup.

## Usage and conversation details

The title bar keeps the latest usage of each connected subscription visible when the sidebar is hidden. Percentages show the fraction **used**. The title bar prioritizes the shorter reported window on narrow screens. Click it or press **Ctrl+U** for reset times, longer windows, the last update, **Refresh** and the provider’s plan page. A tilde marks older or unconfirmed values. Expired windows disappear. A dash means that the provider has not reported a value.

Mark applies account events as the clients emit them. It also checks each account at startup, every 30 seconds and after a turn on that account. The checks run independently in disposable directories. Concurrent checks for one account coalesce. A newer streamed update takes precedence over an outstanding poll. When a client returns no usable report, the title bar marks its previous reading with a tilde. **Ctrl+U** shows the retry timer. Automatic retries for that provider slow from 30 seconds up to four minutes. **Refresh** asks again immediately. **Refresh** or `./run --usage` runs the same check. Codex uses [account/rateLimits/read](https://developers.openai.com/codex/app-server/). Claude Code must identify [its built-in /usage command](https://code.claude.com/docs/en/agent-sdk/typescript#slashcommand) as unambiguous. Mark requests its structured usage report with tools and session persistence disabled. It skips unverified commands. OpenCode reports the Go plan's windows through its own client. These probes send no project messages or source files to a model. Account requests require network access.

The optional `./run --claude-status` reads [Claude Code status line JSON](https://code.claude.com/docs/en/statusline) from standard input. It records only the reported five-hour and weekly counters and reset times. Mark does not change your Claude settings. Account snapshots are machine-local in `$XDG_STATE_HOME/mark/usage.json`, shared by open projects. After changing accounts, refresh and check the timestamps.

The context meter in the composer opens the current conversation’s own figures. It reports token totals, cached input, output, reasoning tokens where available, context use and observed compactions. Input includes cache reads and writes. Output includes reasoning. The context gauge reflects the most recent request. Output speed divides the latest reported output by the time the agent client spent on the turn, including tools and permission waits. The timer advances every second while the client is working. Before the first output count arrives, **char/s** measures visible text received per second. Exact counts and **tok/s** update when the provider supplies them. A provider can defer counts until the turn ends. Explicit visual review turns add to the conversation total and leave the parent’s context gauge intact. Mark leaves native subagent accounting to the provider’s aggregate. For separately launched specialists the meter shows **Lead tokens** and **Team delegates** independently. Their work counts toward the goal budget and leaves the lead's context gauge intact. Activity predating this feature can have missing counters. A tilde can indicate estimated or stale context. Open the meter to see which applies.

**Automatic compaction is on.** Mark configures Codex to try after a turn reaches 80% of its effective context window. Codex can compact earlier or defer the summary. Claude Code and OpenCode use their own thresholds. The conversation menu also offers **Compact now** in an idle Codex or Claude session. One click starts the summary. Compaction may use your subscription. Messages and goals remain saved in Mark. **Ctrl+F** retrieves older details even after the client replaces them with a summary.

If Codex reports a full window after a failed turn, **Compact now** first checks that the saved turns have settled. It never repeats the failed instruction. Review any edits and enter a new instruction to continue.

## How the harness works

Mark’s Rust scheduler manages local sessions, concurrent work, local approval decisions, progress, interruption, session resume and checkpoints. Its adapters speak JSON-RPC to Codex app-server, stream JSON over standard input and output to Claude Code and use the [Agent Client Protocol](https://opencode.ai/docs/cli/acp/) with OpenCode. The official clients run the model and their native subagents. Mark groups streaming updates into 50 ms intervals. It sends important state changes immediately and checkpoints streamed activity in SQLite. The UI shows only activity each client exposes.

## Visual agent

On the latest saved component revision, choose **Visual agent**. Local Chromium compares both sources after page readiness and font loading. This runs the trusted preview code without sending a model prompt.

- **Desktop** (1280 × 800) and **Mobile** (375 × 812) show labeled before and after captures. Use the arrow keys to switch and **Esc** to close. Open the report from the conversation for the revision IDs, viewport, checks and observations.
- The browser checks Tab order and focus, hover, scrolling, horizontal overflow, broken images, console errors, exceptions, dark and restored light preferences, and reduced motion. A trace can include disabled, busy, invalid, pressed, checked and expanded states. A viewport check does not exercise a touchscreen. Inspect motion quality in the live comparison.
- To test a click, set `visual_target` in the trusted profile. Use a single visible, enabled `button[type=button]`, checkbox or radio outside links and forms. Choose a harmless action. Mark checks the target before interacting and reports skipped or unavailable checks separately.
- **Send 2 views** explicitly sends a pair of captures, measurements, the objective and relevant notes to an image-capable Codex or Claude model. This separate read-only review disables tools and leaves the original conversation resumable. Its interpretation appears under **Visual**. **Attach view** in a live comparison instead adds one image to the next regular, editable turn.
- Mark rechecks both source IDs, the working files and saved evidence. After changes, save a new revision or use **Recheck** as appropriate. Browser measurements and model feedback never grant design approval.

## Work on a component

1. Select a component, choose a model and enter a brief. **Ctrl+Enter** or the send button records a baseline, then starts the agent in your project. For manual editing, choose **Save baseline** from the composer’s **+** menu, edit locally and click **Save revision**.
2. **Resume** continues a saved session. **Review with Claude** opens a new session in the same folder. Tasks can run together while memory is available. Share file ownership explicitly when working in parallel. Closing stops workers and preserves the conversation. Reopening never sends a request automatically.
3. **Changes** compares a saved version with the baseline. This includes other people's local edits made during the same time. **Review** compares it with the preceding version in Chromium. Pin feedback on B or use **Attach view** to include the newest capture in the next turn. Reopen the pair to detach it.
4. After reviewing the latest version, choose **Run checks…**. Mark runs focused checks followed by full checks on disposable snapshots. If the checkout changes, save and review a fresh revision. Checks never apply, revert or commit files. Preview and check directories are temporary and never serve as coding workspaces.

## Build on Linux

The shell targets Fedora on Wayland with a Vulkan-capable GPU. It uses the Rust toolchain pinned in `rust-toolchain`. Install Git, rustup, GCC and G++, pkg-config, Clang libraries, Fontconfig, FreeType, libxkbcommon, XCB and Wayland development packages. Browser review also needs Node, npm and sandboxed Chromium. For agents, project servers and validation, install Bubblewrap with user namespaces enabled. Browser evidence requires `--bind-fd` support. For agent use, install the official `codex`, `claude` or `opencode` client and connect it from Mark. This build excludes API-key and gateway fallback.

```sh
cargo build --locked --release
npm ci --prefix tools/browser --ignore-scripts
node tools/browser/node_modules/playwright-core/cli.js install chromium
./run --demo
```

For x86-64 Linux, `./tools/setup-runtime` replaces the two Node setup steps with an isolated, pinned Node and pnpm under `target/runtime` plus Playwright Core and its matching Chromium. The launcher uses the newest debug or release binary. Rebuild after Rust, fixture or review page edits. The comparison page and synthetic fixture are embedded at compile time.

Run `./tools/install-desktop` to install Mark’s application launcher and scalable taskbar icon for your account. Run it again if you move the checkout or change the logo. While Mark is running, desktops with a StatusNotifier tray show the Visor icon. Click it to bring Mark forward or right-click for **Show Mark** and **Quit Mark**. Closing the window also quits Mark.

## Configure project-specific review

For the Next.js adapter, use a trusted Git checkout with a committed pnpm lockfile, a populated offline store and a Next.js development server. Save a private `mark.local.toml` in this directory, or pass `--profile /absolute/path/to/another.local.toml`.

```toml
name = "Studio"
root = "/absolute/path/to/studio"
inventory = "components.json"
preview = "/gallery/{slug}"
initial = "toggle"
heading = "h1"
ready = "[data-preview-ready]"
# visual_target = "button[type='button'][data-demo-toggle]"
# candidate = "/absolute/path/to/another/checkout"
# dark = "button[aria-label='Dark theme']"
# light = "button[aria-label='Light theme']"

[ui]
welcome = "What would you like to work on in Studio?"
chat_placeholder = "Ask about Studio or describe a change…"
components = true
components_label = "Components"

[routes]
toggle = { path = "/controls#toggle", title = "Toggle" }

[agents]
# max_workers = 3
# ask_for_permissions = true
codex_model = "gpt-6.2-astra"
codex_effort = "high"
claude_model = "claude-opus-5-6"
claude_effort = "high"
# opencode_model = "opencode-go/kimi-k3"
# opencode_effort = "default"
instructions = "Follow the project conventions and add tests for the changed control."

[checks]
pnpm = true
focused = [["pnpm", "lint"], ["pnpm", "exec", "playwright", "test", "tests/{slug}.spec.ts"]]
full = [["pnpm", "test"], ["pnpm", "build"]]
```

The `[ui]` fields are optional. The catalog section is off by default. When enabled, Mark reads the active project's local inventory every five seconds, on returning to that project and when you click Refresh. Collapse the section to make more room for conversations. **Ctrl+K** reopens it. If a file is incomplete, Mark shows a warning and keeps the last valid list while it retries. Pins, tasks and drafts follow each slug through reordering, renaming a title or removal and restoration.

The inventory is relative to the project root. For a JSON inventory, use an array like this.

```json
[
  { "slug": "toggle", "title": "Toggle", "group": "Controls", "description": "Toggle a setting." }
]
```

The optional TypeScript adapter reads literal item metadata from static imports ending in `/item.ts`. It expects name, title, layer and tier fields. The catalog is parsed as text. The adapter skips foundation entries. A project can override the default route and expected heading per slug, supply a pair of theme button selectors, or use media preferences alone. Omit `heading` or `ready` if the project does not use them. The default server adapter supports Next.js and pnpm. For a self-contained HTML page set `standalone_html = true` and `preview = "/{slug}.html"` at the top level, and set `pnpm = false` in `[checks]`. This adapter allows inline scripts, inline styles and data images.

A profile can add `[references]` with a relative `path` and an `export` name for a literal TypeScript reference map. Provider labels and titles appear in the catalog and its filter. [Reference parsing](src/project/references.rs) supports a group, title overrides and shorthand rules. Mark reads the declarations locally without evaluating the module or fetching links.

Adapt the model IDs, instructions and validation commands to your project. Leave `max_workers` unset or set it to zero for no fixed worker cap. A positive value limits simultaneous jobs, including the lead and specialists. With one spare slot, specialists run in sequence. Each command is an argument array. Mark expands `{slug}` and sets `MARK_COMPONENT`. Both check lists must be nonempty to enable Run checks. Checks run without external network access, with a 30-minute timeout per command. With `pnpm = true` Mark copies the local package store and installs dependencies offline with a frozen lockfile and lifecycle scripts disabled. Make sure your store already has all required packages, including those used by nested installations. Dry runs use disposable copies of current local files.

```sh
./run --list
./run
./run --item toggle --base 1
./run --item toggle --smoke
./run --item toggle --verify focused
./run --item toggle --verify full
```

For **Open review** or **Review local files**, the default baseline is the commit at startup. `--base 1` selects its first parent, with up to 12 first-parent commits available. B captures the visible working files when a review opens, including untracked files that Git does not ignore. For a clean checkout the two snapshots can match. Mark shows this explicitly. Stop the review and reopen it to pick up edits. Restart Mark to refresh commit history or load edits to profile settings.

### Trusted extensions

Add only the entries you trust to the selected profile. Use absolute paths. Omit unused lists.

```toml
[extensions]
skills = ["/absolute/path/to/skills/focus-check/SKILL.md"]
plugins = ["/absolute/path/to/local-plugin"]

[[extensions.mcp]]
name = "local-review"
command = "/absolute/path/to/standalone-review-server"
tools = ["check_focus"]
```

Choose Codex, open **Extensions** from the composer’s **+** or **Ctrl+P**, and select one entry for the next message. Use **Esc** to go back and remove a selection with its close button. Rescan to pick up changed payloads. Restart Mark to load an edited profile. Mark verifies the profile and payload before use. Queues, steering, goals and visual reviews never inherit this selection.

- A skill needs a dedicated directory and a `SKILL.md` with a valid name. Mark verifies that Codex discovered the selected skill. A local `plugin.json` or `.codex-plugin/plugin.json` can supply individual skills and standalone tools through the [supported manifest subset](src/extensions/inventory.rs).
- Sending may start the chosen local stdio server for discovery. The server runs without network, checkout or login access. Use a self-contained executable that needs no custom arguments, environment variables or external assets. Selecting a tool and sending the message authorizes one matching call by the main agent. Mark declines repeated calls and forms that request more input. With interactive permissions, you can review the server and tool before allowing that call. The dialog omits raw arguments, which can contain sensitive data. Stop the turn to cancel.
- Mark leaves remote servers, credential flows, hooks, automatic installation and other provider integrations disabled. Unavailable entries explain why they cannot run. A conflicting inherited provider configuration can block startup. Mark never rewrites those settings.

## Keyboard and review controls

| Control | Effect |
| --- | --- |
| Ctrl+O | Add a Git folder |
| Ctrl+N | Start a new project chat |
| Ctrl+P | Search conversations, projects, commands and extensions |
| Ctrl+P then @ or # | Find a file or declaration. Enter inserts its location and Shift+Enter includes an excerpt |
| Ctrl+G | Edit a goal, authorize a run or inspect earlier goals |
| Ctrl+Shift+G | Review local Git changes, select a diff and preview an eligible undo |
| Ctrl+M | Choose a model and effort before sending |
| Ctrl+U | Show or hide accounts and usage |
| Ctrl+F | Find saved messages, commands, output and subagent activity |
| Enter / Shift+Enter in chat | Send or add a new line |
| Ctrl+B | Collapse or reopen the sidebar |
| Ctrl+K | Open the sidebar and focus component search |
| Ctrl+D | Pin or unpin the current component outside the brief |
| Ctrl+L | Focus the chat input or local review brief |
| Up / Down, Enter | Select and open a review |
| Escape | Leave the brief, clear filters or cancel pin placement |
| Ctrl+Shift+R | Start or stop the current comparison |
| Both / A / B, Swap | Change layout while preserving frame identity |
| Fit / 320 / 375 / 1280 | Change the actual frame width |
| Dark, Reduce motion, Reset | Match preferences or reload the two examples |
| Pin note | Click a point in either preview or press Enter on Pin note to begin keyboard placement |
| Tab, arrows, Shift+arrows, Enter | Switch targets, move by 1 or 10 pixels, then open a note at that point |

Briefs save locally while you type and flush on normal shutdown. Opening a comparison leaves the brief in Mark. The first send uses the brief as the original objective. Later edits to the brief stay local. Use the follow-up field to send new instructions. Pin notes can accompany the next turn on their source. A preference alone never applies files.

## Storage and trust

Mark serves a static loopback controller with two independent origins. A Playwright process talks to Rust over pipes. Each Next.js preview runs in a disposable tree. Use trusted projects, commands and probes. Cookies can be shared across ports. Use fixture data and avoid authenticated browser sessions.

Bubblewrap allows agents to edit the selected checkout, with Git metadata mounted read-only. Each conversation has a separate session identity. Codex and Claude have isolated conversation storage. OpenCode uses its client-managed account and session database. Snapshot exclusions do not hide files from local agents. This is a write boundary. Mark masks its private state and unrelated client sign-in paths. Much of the remaining host filesystem is readable. Provider clients, shell commands and Next.js preview servers can use the network. The agents can read project files and transmit context to their services. Keep sensitive material out of these projects. Mark applies permission and compaction settings to isolated client processes and leaves global client settings alone.

Mark excludes Git internals, common secret files and build outputs from snapshots. It rejects symlinks, submodules and trees over 64 MiB. Check the exclusions in `src/snapshot.rs` for other project layouts. Saved component versions use private, content-addressed blobs. Local comparisons without a saved revision record hashes only. Keep an independent backup of important work.

Review history lives in `$XDG_STATE_HOME/mark/reviews.sqlite3`, defaulting to `~/.local/state/mark`. Each record stores the component, both source hashes and the selected side. Notes include the element, point and viewport. Closing Chromium or stopping the review releases the preview workers and removes their disposable trees under `$XDG_CACHE_HOME/mark`. A hard crash can leave these directories behind. Saved notes, component pins, briefs and preferences survive a restart. Component pins and briefs follow the project and slug across catalog reordering. Unsaved browser state does not.

Task history, messages, tool output, legacy draft folders, captures and provider data live under the same private state root. These records may contain sensitive project material. Each project has one active desktop writer. A checkout marker separates project state. Replacing the project directory while Mark is running blocks new work there. Mark retains recovery and Undo for previous releases’ applied operations. On restart Mark reconciles interrupted operations and blocks uncertain writes. If a conflict appears, preserve the current files, any `.mark-swap-…` siblings and the state directory for inspection. Empty directories can remain after undo. Archives and provider state currently have no automatic expiration.

## Verify

```sh
cargo fmt --check
cargo clippy --locked --all-targets --features ui-tests -- -D warnings
cargo test --locked --features ui-tests -- --include-ignored
node --test tools/browser/visual.test.mjs
cargo test --release --locked --features ui-tests bench_ -- --ignored --nocapture --test-threads=1
cargo build --locked --release
./run --demo --smoke
./run --demo --ui-smoke
MARK_TEST_REVIEW=1 ./run --demo --ui-smoke
```

The full suite needs Python 3, Git, Bubblewrap, the browser runtime, local sockets and a working graphics backend. Tests use disposable Git repositories and offline peers for the three provider protocols. When standalone clients and Linux namespaces are available, the [OpenCode check](src/harness/opencode/offline.rs) verifies configuration and empty session resume. [Codex](tools/verification/codex-native.py) and [Claude Code](tools/verification/claude-native.py) tests run the installed clients against scripted model responses on isolated loopback. The test checkout, home and client history are disposable. No login, external API or paid inference is involved. Run `cargo test --locked installed_ -- --nocapture` to see whether client checks ran or were skipped. The [protocol matrix](docs/codex-local.md) records the tested versions and limitations. Run the [release benchmarks](docs/performance.md) separately on an idle machine for meaningful timings.

The [team workflow](src/worker/tests/delegation.rs) exercises a single submission, concurrent and sequential work, report exchange, account changes, cancellation, recovery and [real Chromium captures](src/worker/tests/delegation/visual.rs). The [installed Codex test](src/harness/delegation/offline.rs) runs Astra code mode with scripted responses and two offline child processes. The [installed Claude test](src/harness/claude/offline.rs) checks text-only and image reviews with a local test endpoint.

The [end-to-end fixture](src/worker/tests/local.rs) exercises goals, two children and a nested failure, approvals, steering, interruption, recovery, Git undo and real Chromium on a dirty checkout. Other fixtures cover SQLite upgrades, account changes, stale notifications, malformed streams, interrupted writes, denial, compaction, process cleanup and restoring drafts across projects. The interface suite renders fixture states in `target/gallery`. Inspect both normal and narrow sizes.

Smoke tests use an in-memory journal. The browser probe checks real input, swapped state, distinct assets, viewport, motion preferences, theme, reset and the revision on a saved note. For project-specific checks, `--smoke --probe /path/to/check.mjs` runs a trusted local module exporting an async default function that receives `{ page, frames, ids }`. Keep private probes outside this repository.
