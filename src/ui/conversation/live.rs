//! The end of the conversation: what a running turn is doing now, and what a
//! finished one took. Both rows have the same height, so one replaces the
//! other without moving anything.
use super::*;
use crate::flow::Summary;

const HEIGHT: f32 = 26.;
// One sweep of light over the word, drawn often enough to look smooth. Every
// frame repaints the open conversation, so it is not drawn more often.
const SWEEP: Duration = Duration::from_millis(1900);
const FRAMES: f32 = 20.;

/// The work of a running turn in one word, from the entries it has reported.
fn activity(p: &Panel) -> &'static str {
    let last = p.timeline.iter().rev().find(|l| l.agent.is_empty());
    match last {
        Some(l) if l.kind == "assistant" && tone(&l.status) == FOCUS => "Writing",
        Some(l) if !message(l) && l.kind != "reasoning" && tone(&l.status) == FOCUS => "Working",
        Some(l) if l.kind != "user" => "Thinking",
        _ if ["Connecting", "Checking ", "Requested "]
            .iter()
            .any(|s| p.status.starts_with(s)) =>
        {
            "Connecting"
        }
        _ => "Thinking",
    }
}

/// A status that says more than which client and model are running.
fn remark(status: &str) -> Option<(String, u32)> {
    let known = [
        "Codex · ",
        "Claude · ",
        "OpenCode · ",
        "Connecting",
        "Checking ",
        "Requested ",
        "Spawning subagent",
        "Steering delivered",
        "Permission requested",
    ];
    if status.is_empty() || known.iter().any(|s| status.starts_with(s)) {
        return None;
    }
    let words = match status.strip_prefix("Claude allowance · ") {
        Some("allowed_warning") => "Close to the limit of your Claude plan",
        Some("rejected") => "Your Claude plan has reached its limit",
        Some(_) => return None,
        None => status,
    };
    let calm = words.starts_with("Retrying");
    Some((first_line(words, 100), if calm { MUTED } else { AMBER }))
}

fn mix(from: u32, to: u32, at: f32) -> Hsla {
    let part = |shift: u32| {
        let (a, b) = ((from >> shift & 0xff) as f32, (to >> shift & 0xff) as f32);
        ((a + (b - a) * at).round() as u32) << shift
    };
    rgb(part(16) | part(8) | part(0)).into()
}
/// A soft band of light that travels over the letters. Only colors change, so
/// the text is laid out once.
fn glow(label: &str, at: f32) -> Vec<(std::ops::Range<usize>, HighlightStyle)> {
    const REACH: f32 = 0.45;
    let count = label.chars().count().max(1) as f32;
    let center = -REACH + at * (1. + 2. * REACH);
    label
        .char_indices()
        .enumerate()
        .map(|(n, (start, c))| {
            let away = ((n as f32 + 0.5) / count - center).abs() / REACH;
            let near = (1. - away).max(0.);
            (
                start..start + c.len_utf8(),
                HighlightStyle {
                    color: Some(mix(MUTED, INK, near * near * (3. - 2. * near))),
                    ..Default::default()
                },
            )
        })
        .collect()
}
fn sweep(label: SharedString, moving: bool) -> AnyElement {
    let word = div().text_size(px(UI)).line_height(px(20.));
    if !moving {
        return word.text_color(rgb(BODY)).child(label).into_any_element();
    }
    word.with_animation(
        "live-label",
        Animation::new(SWEEP).repeat().with_max_fps(FRAMES),
        move |el, at| {
            let highlights = glow(&label, at);
            el.child(StyledText::new(label.clone()).with_highlights(highlights))
        },
    )
    .into_any_element()
}

/// The local time of an entry, with its date once that is not today.
pub(super) fn clock(at: i64) -> Option<String> {
    fn local(at: i64) -> Option<libc::tm> {
        let mut parts = std::mem::MaybeUninit::uninit();
        // SAFETY: both pointers are valid, and a null result means the time
        // could not be written.
        unsafe {
            (!libc::localtime_r(&at, parts.as_mut_ptr()).is_null()).then(|| parts.assume_init())
        }
    }
    if at <= 0 {
        return None;
    }
    let (then, today) = (local(at)?, local(crate::subscriptions::now())?);
    let time = format!("{:02}:{:02}", then.tm_hour, then.tm_min);
    if (then.tm_year, then.tm_yday) == (today.tm_year, today.tm_yday) {
        return Some(time);
    }
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let month = MONTHS.get(then.tm_mon as usize)?;
    Some(format!("{month} {}, {time}", then.tm_mday))
}

pub(super) fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}
/// Added and removed lines, in the colors they have in the diff itself.
pub(super) fn delta((added, removed): (usize, usize)) -> Option<Div> {
    (added + removed > 0).then(|| {
        row()
            .gap(px(5.))
            .flex_shrink_0()
            .when(added > 0, |r| r.child(figures(format!("+{added}"), ADDED)))
            .when(removed > 0, |r| {
                r.child(figures(format!("−{removed}"), REMOVED))
            })
    })
}

/// A patch as selectable text. The signs keep their meaning without color.
pub(in crate::ui) fn patch(id: String, body: &str) -> SelectableText {
    let mut highlights = Vec::new();
    let mut start = 0;
    for line in body.split_inclusive('\n') {
        let color = match line.as_bytes().first() {
            Some(b'+') => Some(ADDED),
            Some(b'-') => Some(REMOVED),
            Some(b'@') => Some(MUTED),
            _ => None,
        };
        if let Some(color) = color {
            highlights.push((
                start..start + line.len(),
                HighlightStyle {
                    color: Some(rgb(color).into()),
                    ..Default::default()
                },
            ));
        }
        start += line.len();
    }
    SelectableText::new(id, body.to_owned())
        .highlights(highlights)
        .in_paint_order()
}

impl Desk {
    /// Work in progress and outcomes that need words. A finished answer
    /// already says that it is finished.
    pub(super) fn status_line(&self, p: &Panel) -> Option<(String, u32)> {
        if p.approval.is_some() {
            return None;
        }
        if p.problem {
            return Some((p.status.clone(), WARN));
        }
        if active(p.phase) {
            // Only a turn has a clock. Other steps name themselves.
            let words = if p.meter_at.is_some() || p.status.is_empty() {
                if p.timeline.is_empty() && p.meter_at.is_none() {
                    "Working"
                } else {
                    activity(p)
                }
            } else {
                &p.status
            };
            return Some((words.to_owned(), MUTED));
        }
        if p.status.is_empty() || (self.is_chat() && p.phase == Phase::Ready && !p.needs_check) {
            return None;
        }
        let color = match super::super::status(p).1 {
            FOCUS => MUTED,
            color => color,
        };
        Some((p.status.clone(), color))
    }

    pub(super) fn status_row(&self, window: &Window, cx: &Context<Self>) -> Div {
        let Some(p) = self.agents.panels.get(&self.index) else {
            return div();
        };
        let Some((label, color)) = self.status_line(p) else {
            return div();
        };
        if active(p.phase) {
            return self.live_row(p, label, window, cx);
        }
        let account = p
            .provider
            .filter(|v| p.phase == Phase::Failed && models::access(*v, cx).closed());
        let settled = !self.busy();
        column()
            .gap_1()
            .py_1()
            .child(
                row()
                    .min_h(px(HEIGHT))
                    .child(
                        text(label.clone(), UI, color)
                            .id("agent-status")
                            .role(Role::Status)
                            .aria_label(label)
                            .test_support()
                            .min_w_0()
                            .line_height(px(20.)),
                    )
                    // The remedy belongs next to the failure it explains.
                    .when_some(account, |r, account| {
                        r.child(
                            action(
                                "connect-failed",
                                format!("Connect {}", accounts::account_name(account)),
                            )
                            .on_click(cx.listener(
                                move |this, _, window, cx| this.connect(account, window, cx),
                            )),
                        )
                    })
                    .when(settled && p.needs_check && p.can_undo, |r| {
                        r.child(action("retry-verify", "Retry checks").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.command(Action::Verify, cx);
                            },
                        )))
                    })
                    .when(settled && p.can_undo && p.phase != Phase::Conflict, |r| {
                        r.child(action("undo", "Undo…").ghost().on_click(
                            cx.listener(|this, _, window, cx| this.ask(Confirm::Undo, window, cx)),
                        ))
                    }),
            )
            // Older tasks carry one response instead of a transcript.
            .when(p.timeline.is_empty() && !p.text.is_empty(), |el| {
                el.child(
                    div()
                        .text_size(px(READ))
                        .line_height(px(22.))
                        .text_color(rgb(BODY))
                        .child(SelectableText::new("agent-response", p.text.clone())),
                )
            })
    }

    fn live_row(&self, p: &Panel, label: String, window: &Window, cx: &Context<Self>) -> Div {
        let elapsed = p
            .meter_at
            .map(|at| insights::duration(Some(at.elapsed().as_secs() * 1000)));
        let running = self.agents.thread.roster(p).running;
        let tokens = p
            .metrics
            .as_ref()
            .filter(|_| p.meter_at.is_some())
            .and_then(|m| m.last.output)
            .filter(|n| *n > 0)
            .map(|n| format!("{} tokens", insights::number(Some(n))));
        let facts = [
            elapsed,
            tokens,
            (running > 0).then(|| plural(running, "agent")),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("  ·  ");
        // Nobody watches a window in the background, so nothing moves there.
        let moving = window.is_window_active() && !cx.reduce_motion();
        row().py_1().child(
            row()
                .h(px(HEIGHT))
                .min_w_0()
                .gap(px(10.))
                .child(
                    div()
                        .id("agent-status")
                        .role(Role::Status)
                        .aria_label(label.clone())
                        .min_w_0()
                        .truncate()
                        .child(sweep(label.into(), moving))
                        .test_support(),
                )
                .when(!facts.is_empty(), |r| r.child(figures(facts, MUTED)))
                .when_some(
                    remark(&p.status).filter(|_| p.meter_at.is_some()),
                    |r, (s, c)| r.child(text(s, META, c).min_w_0().truncate()),
                ),
        )
    }

    /// One quiet line under a finished turn.
    pub(super) fn turn_row(&self, line: &Line, cx: &Context<Self>) -> Div {
        let Ok(turn) = serde_json::from_str::<Summary>(&line.text) else {
            return div();
        };
        let mut model = self.model_name(
            &crate::flow::Choice {
                login: None,
                provider: self
                    .agents
                    .panels
                    .get(&self.index)
                    .and_then(|p| p.provider)
                    .unwrap_or(Provider::Codex),
                model: turn.model.clone(),
                effort: String::new(),
            },
            cx,
        );
        if let Some(effort) = models::effort_label(&turn.effort) {
            model = format!("{model} {effort}");
        }
        let dot = || caption("·").text_color(rgb(FAINT));
        let time = clock(line.at);
        let group = SharedString::from(format!("turn-{}", line.key));
        row().group(group.clone()).py_1().child(
            row()
                .id(format!("turn-{}", line.key))
                .h(px(HEIGHT))
                .min_w_0()
                .gap(px(7.))
                .child(figures(
                    format!("Worked for {}", insights::duration(Some(turn.elapsed_ms))),
                    MUTED,
                ))
                .when(turn.files > 0, |r| {
                    r.child(dot())
                        .child(caption(plural(turn.files, "file")).flex_shrink_0())
                        .children(delta((turn.added, turn.removed)))
                })
                .child(dot())
                .child(caption(model).min_w_0().truncate())
                .when_some(turn.tokens.filter(|n| *n > 0), |r, n| {
                    r.child(dot()).child(figures(
                        format!("{} tokens", insights::number(Some(n))),
                        MUTED,
                    ))
                })
                .when_some(time, |r, time| {
                    r.child(revealed(group, figures(time, MUTED).pl_1()))
                })
                .test_support(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn panel(lines: &[(&str, &str, &str)], status: &str) -> Panel {
        Panel {
            phase: Phase::Running,
            status: status.into(),
            timeline: lines
                .iter()
                .enumerate()
                .map(|(n, (kind, title, status))| Line {
                    key: n.to_string(),
                    kind: (*kind).into(),
                    title: (*title).into(),
                    status: (*status).into(),
                    ..Default::default()
                })
                .collect::<Vec<_>>()
                .into(),
            ..Default::default()
        }
    }

    #[::core::prelude::v1::test]
    fn one_word_follows_what_the_provider_reported_last() {
        let user = ("user", "You", "");
        for (lines, status, word) in [
            (vec![user], "Connecting", "Connecting"),
            (vec![user], "Checking Codex sign-in and model", "Connecting"),
            (vec![user], "Codex · gpt-6.2-astra · high", "Thinking"),
            (
                vec![user, ("command", "cargo test", "running")],
                "",
                "Working",
            ),
            (
                vec![user, ("command", "cargo test", "done · 1.2s")],
                "",
                "Thinking",
            ),
            (
                vec![user, ("reasoning", "Reasoning summary", "running")],
                "",
                "Thinking",
            ),
            (
                vec![user, ("assistant", "Codex", "streaming")],
                "",
                "Writing",
            ),
        ] {
            assert_eq!(activity(&panel(&lines, status)), word, "{lines:?}");
        }
    }

    #[::core::prelude::v1::test]
    fn only_a_status_worth_reading_is_shown_beside_it() {
        assert_eq!(remark("Claude · Bash"), None);
        assert_eq!(remark("Claude allowance · allowed"), None);
        assert_eq!(
            remark("Retrying · Overloaded"),
            Some(("Retrying · Overloaded".into(), MUTED))
        );
        assert_eq!(remark("Claude allowance · rejected").unwrap().1, AMBER);
    }

    #[::core::prelude::v1::test]
    fn the_light_passes_over_the_whole_word_and_leaves_it() {
        let lit = |at: f32| {
            glow("Thinking", at)
                .into_iter()
                .map(|(_, style)| style.color.unwrap().l)
                .collect::<Vec<_>>()
        };
        let rest = Hsla::from(rgb(MUTED)).l;
        assert!(lit(0.).iter().all(|l| (l - rest).abs() < 0.02));
        assert!(lit(1.).iter().all(|l| (l - rest).abs() < 0.02));
        let middle = lit(0.5);
        assert!(middle[3] > rest + 0.2 && middle[3] > middle[0]);
        assert_eq!(glow("Né", 0.5)[1].0, 1..3);
    }

    #[::core::prelude::v1::test]
    fn entries_without_a_time_say_nothing() {
        assert_eq!(clock(0), None);
        let now = clock(crate::subscriptions::now()).unwrap();
        assert!(now.len() == 5 && now.as_bytes()[2] == b':');
        assert!(clock(86_400 * 400).unwrap().contains(' '));
    }
}
