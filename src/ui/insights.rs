//! One set of account limits for all open projects. Only turn metrics travel
//! with a conversation. Polls run on the worker, never on GPUI's main thread.
use super::*;
use crate::{
    harness::Limit,
    meter::Metrics,
    subscriptions::{Book, Reading, now, reset, window as period},
};

#[derive(Default)]
pub(super) struct Accounts {
    book: Book,
    enabled: bool,
    started: bool,
    loading: [bool; COUNT],
    pending: [bool; COUNT],
    newer: [bool; COUNT],
    unavailable: [bool; COUNT],
    failures: [u8; COUNT],
    retry_after: [i64; COUNT],
    // What the client said about its sign-in, once it has.
    connected: [Option<bool>; COUNT],
}
impl Accounts {
    fn refresh(&mut self, tx: &Handle, only: Option<Provider>) {
        if !self.enabled {
            return;
        }
        for (i, p) in PROVIDERS.into_iter().enumerate() {
            if only.is_some_and(|v| v != p) {
                continue;
            }
            // OpenCode is optional, so it is asked only once it is connected.
            if !self.connected[i].unwrap_or(p != Provider::OpenCode) || self.retry_after[i] > now()
            {
                continue;
            }
            if self.loading[i] {
                self.pending[i] |= only.is_some();
                continue;
            }
            self.retry_after[i] = 0;
            self.newer[i] = false;
            self.loading[i] = tx.send(Request::ReadLimits(p)).is_ok();
        }
    }

    fn received(
        &mut self,
        limits: Vec<Limit>,
        polled: Option<Provider>,
    ) -> (Book, Option<Provider>) {
        let mut retry = None;
        let mut stale = false;
        for (i, p) in PROVIDERS.into_iter().enumerate() {
            if polled == Some(p) {
                self.loading[i] = false;
                stale = self.newer[i];
                if !stale {
                    self.unavailable[i] = limits.is_empty();
                    if self.unavailable[i] {
                        self.failures[i] = (self.failures[i] + 1).min(4);
                        self.retry_after[i] = now() + (30 << (self.failures[i] - 1));
                    } else {
                        self.failures[i] = 0;
                        self.retry_after[i] = 0;
                    }
                }
                if std::mem::take(&mut self.pending[i]) {
                    retry = Some(p);
                }
            } else if limits.iter().any(|r| r.provider == p) {
                self.unavailable[i] = false;
                self.failures[i] = 0;
                self.retry_after[i] = 0;
                self.newer[i] = self.loading[i];
            }
        }
        let mut delta = Book::default();
        if !stale {
            delta.ingest(limits, now());
        }
        self.book.merge(delta.0.clone(), now());
        (delta, retry)
    }
}
impl Global for Accounts {}
pub(super) fn enable(cx: &mut App) {
    cx.set_global(Accounts {
        enabled: true,
        book: Book::load(),
        ..Default::default()
    });
}
/// A sign-in was confirmed or lost.
pub(super) fn connected(p: Provider, yes: bool, cx: &mut App) {
    let i = p.slot();
    let accounts = cx.global_mut::<Accounts>();
    if accounts.connected[i] != Some(yes) {
        accounts.connected[i] = Some(yes);
        accounts.unavailable[i] = false;
        accounts.failures[i] = 0;
        accounts.retry_after[i] = 0;
    }
}
const PROVIDERS: [Provider; COUNT] = Provider::ALL;
const COUNT: usize = Provider::ALL.len();

pub(super) fn number(n: Option<u64>) -> String {
    match n {
        None => "—".into(),
        Some(v) if v >= 1_000_000 => format!("{:.2}M", v as f64 / 1e6),
        Some(v) if v >= 1_000 => format!("{:.1}k", v as f64 / 1e3),
        Some(v) => v.to_string(),
    }
}
fn exact(n: Option<u64>) -> String {
    n.map(|n| {
        n.to_string()
            .chars()
            .rev()
            .collect::<Vec<_>>()
            .chunks(3)
            .map(|part| part.iter().collect::<String>())
            .collect::<Vec<_>>()
            .join(",")
            .chars()
            .rev()
            .collect()
    })
    .unwrap_or_else(|| "—".into())
}
pub(super) fn speed(m: &Metrics) -> String {
    m.speed()
        .filter(|v| *v != 0. || m.visible_chars == 0)
        .map(|n| format!("{n:.1} tok/s"))
        .or_else(|| m.char_speed().map(|n| format!("{n:.1} char/s")))
        .unwrap_or_else(|| "— tok/s".into())
}
pub(super) fn duration(n: Option<u64>) -> String {
    match n {
        Some(n) if n >= 60000 => format!("{}m {:02}s", n / 60000, n / 1000 % 60),
        Some(n) if n >= 10000 => format!("{}s", n / 1000),
        Some(n) => format!("{:.1}s", n as f64 / 1000.),
        None => "—".into(),
    }
}
pub(super) fn context(m: &Metrics) -> Option<f64> {
    let n = m.total.context_limit?;
    if n == 0 {
        return None;
    }
    Some(100. * m.total.context_used? as f64 / n as f64)
}
fn tone(p: f64) -> u32 {
    if p >= 95. {
        WARN
    } else if p >= 80. {
        AMBER
    } else {
        BODY
    }
}
fn bar(value: Option<f64>) -> Div {
    let pct = value.unwrap_or_default().clamp(0., 100.);
    div()
        .h(px(3.))
        .rounded_full()
        .bg(rgb(0x3a3a3a))
        .when(value.is_some(), |b| {
            b.child(
                div()
                    .h_full()
                    .rounded_full()
                    .w(relative(pct as f32 / 100.))
                    .bg(rgb(tone(pct))),
            )
        })
}
fn percent(reading: &Reading) -> String {
    let limit = &reading.value;
    match limit.used_percent {
        Some(n) => format!("{n:.0}%"),
        None => match limit.status.as_str() {
            "allowed" => "Available".into(),
            "allowed_warning" => "Near limit".into(),
            "rejected" => "At limit".into(),
            _ => "—".into(),
        },
    }
}
fn data(label: &'static str, value: String) -> Div {
    row()
        .w_full()
        .h(px(24.))
        .child(text(label, UI, MUTED).flex_1())
        .child(figures(value, INK).text_size(px(UI)))
}
/// The window to show when there is room for one: the shorter one, unless a
/// longer one is about to stop work.
fn headline<'a>(reports: &[&'a Reading]) -> Option<&'a Reading> {
    let used = |r: &Reading| r.value.used_percent;
    let first = reports
        .iter()
        .find(|r| used(r).is_some())
        .or_else(|| reports.first())
        .copied()?;
    let tight = reports
        .iter()
        .filter(|r| used(r).is_some_and(|p| p >= 80.))
        .max_by(|a, b| used(a).unwrap().total_cmp(&used(b).unwrap()))
        .copied();
    Some(match tight {
        Some(tight) if used(tight) > used(first) => tight,
        _ => first,
    })
}

fn current(p: &Panel) -> Option<Metrics> {
    let mut m = p.metrics.as_deref()?.clone();
    if let Some(at) = p.meter_at {
        m.elapsed_ms = at.elapsed().as_millis() as u64;
    }
    Some(m)
}
impl Desk {
    pub(super) fn refresh_usage(tx: &Handle, only: Option<Provider>, cx: &mut Context<Self>) {
        let accounts = cx.global_mut::<Accounts>();
        accounts.refresh(tx, only);
    }
    pub(super) fn watch_usage(tx: &Handle, window: &mut Window, cx: &mut Context<Self>) {
        let accounts = cx.global_mut::<Accounts>();
        if !accounts.enabled {
            return;
        }
        let primary = !accounts.started;
        accounts.started = true;
        if primary {
            Self::refresh_usage(tx, None, cx);
        }
        cx.spawn_in(window, async move |view, cx| {
            let mut seconds = 0u64;
            let mut listed = false;
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                seconds += 1;
                let cache = if primary && seconds.is_multiple_of(10) {
                    Some(cx.background_executor().spawn(async { Book::load() }).await)
                } else {
                    None
                };
                if view
                    .update_in(cx, |this, _, cx| {
                        // Only a visible clock needs a new frame each second.
                        if this.front {
                            if this
                                .agents
                                .panels
                                .get(&this.index)
                                .is_some_and(|p| p.meter_at.is_some())
                            {
                                this.refresh(Region::Stream, cx);
                            } else if this.usage_open || this.meter_open {
                                this.refresh(Region::Usage, cx);
                            }
                        }
                        if this.usage_open || this.models.open || this.unconnected(cx) {
                            this.watch_install(cx);
                        }
                        // The window is up. Get the model menu ready, and keep
                        // it current while Mark stays open.
                        if primary && (!listed || seconds.is_multiple_of(1800)) {
                            listed |= this.preload_models(cx);
                        }
                        if primary {
                            for (i, p) in PROVIDERS.into_iter().enumerate() {
                                let at = cx.global::<Accounts>().retry_after[i];
                                if at > 0 && at <= now() {
                                    cx.global_mut::<Accounts>().refresh(&this.tx, Some(p));
                                }
                            }
                        }
                        if let Some(book) = cache {
                            // Reading the shared file must not repaint an
                            // unchanged title bar every ten seconds.
                            let accounts = cx.global::<Accounts>();
                            let newer = PROVIDERS.map(|p| {
                                let at = |b: &Book| b.for_provider(p, now()).map(|r| r.at).max();
                                let cached = at(&book);
                                cached > at(&accounts.book) && cached.is_some()
                            });
                            if newer.contains(&true) {
                                let accounts = cx.global_mut::<Accounts>();
                                for (i, p) in PROVIDERS.into_iter().enumerate() {
                                    let cached = book.for_provider(p, now()).map(|r| r.at).max();
                                    if newer[i] && cached.is_some_and(|at| now() - at < 30) {
                                        accounts.unavailable[i] = false;
                                        accounts.failures[i] = 0;
                                        accounts.retry_after[i] = 0;
                                    }
                                }
                                accounts.book.merge(book.0, now());
                            }
                            if seconds.is_multiple_of(30) {
                                Self::refresh_usage(&this.tx, None, cx);
                            }
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn update_limits(
        tx: &Handle,
        limits: Vec<Limit>,
        polled: Option<Provider>,
        cx: &mut Context<Self>,
    ) {
        let accounts = cx.global_mut::<Accounts>();
        let (delta, retry) = accounts.received(limits, polled);
        if accounts.enabled && !delta.0.is_empty() {
            cx.background_executor()
                .spawn(async move {
                    let _ = delta.save();
                })
                .detach();
        }
        if retry.is_some() {
            Self::refresh_usage(tx, retry, cx);
        }
    }

    pub(super) fn toggle_usage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let open = !self.usage_open;
        self.dismiss(window, cx);
        self.usage_open = open && self.project.profile.is_some();
        if self.usage_open && cx.global::<Accounts>().enabled {
            self.fetch_models(false, cx);
        }
        cx.notify();
    }
    fn toggle_meter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let open = !self.meter_open;
        self.dismiss(window, cx);
        self.meter_open = open;
        cx.notify();
    }

    /// Both accounts, always in the same place. Fixed-width figures keep a
    /// refreshed value from moving anything.
    pub(super) fn usage_button(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        if self.project.profile.is_none() {
            return div();
        }
        let accounts = cx.global::<Accounts>();
        let time = now();
        let rail = if self.rail_open(cx) {
            layout::width(cx)
        } else {
            80.
        };
        let wide = f32::from(chrome::content_size(window).width) - rail >= 720.;
        // The list scrolls before it can leave a short window.
        let tall = f32::from(chrome::content_size(window).height) - chrome::HEIGHT - 90.;
        let open = self.usage_open;
        let mut button = row()
            .id("plan-usage")
            .role(Role::Button)
            .aria_label("Subscription usage")
            .aria_expanded(open)
            .test_support()
            .h(px(26.))
            .px_2()
            .gap(px(14.))
            .flex_shrink_0()
            .rounded(px(RADIUS))
            .cursor_pointer()
            .when(open, |r| r.bg(rgb(SELECTED)))
            .hover(|r| r.bg(rgb(HOVER)));
        let mut any = false;
        for (ix, p) in PROVIDERS.into_iter().enumerate() {
            let waiting = accounts::signing_in(p, cx);
            if !waiting && !self.linked(p, cx) {
                continue;
            }
            any = true;
            let reports = accounts.book.for_provider(p, time).collect::<Vec<_>>();
            let mut group = row().gap(px(6.)).child(caption(accounts::account_name(p)));
            if waiting {
                button = button.child(group.child(caption("Signing in").text_color(rgb(BODY))));
                continue;
            }
            group = match headline(&reports) {
                Some(r) => {
                    let used = r.value.used_percent;
                    let stale = r.stale(time) || accounts.unavailable[ix];
                    let color = match used {
                        _ if stale => MUTED,
                        Some(used) => tone(used),
                        None => BODY,
                    };
                    group
                        .when(wide && used.is_some(), |g| {
                            g.child(figures(period(&r.value), FAINT))
                        })
                        .child(
                            figures(
                                format!("{}{}", if stale { "~" } else { "" }, percent(r)),
                                color,
                            )
                            .min_w(px(30.)),
                        )
                }
                None => group.child(figures("–", MUTED).min_w(px(30.))),
            };
            button = button.child(group);
        }
        if !any {
            button = button.child(text("Connect an account", META, BODY));
        }
        div()
            .relative()
            .flex_shrink_0()
            .child(
                button
                    .when(!open, |b| {
                        b.tooltip(|w, cx| Tooltip::new("Subscription usage  Ctrl U").build(w, cx))
                    })
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, event, w, cx| {
                        if !this.just_shut(event) {
                            this.toggle_usage(w, cx)
                        }
                    })),
            )
            .when(open, |el| {
                el.child(
                    deferred(
                        div()
                            .absolute()
                            .top(px(32.))
                            .right_0()
                            .child(appear("usage-in", self.plans(tall, cx))),
                    )
                    .with_priority(2),
                )
            })
    }

    /// Context use at a glance, and everything the provider reported behind it.
    pub(super) fn meter_button(&self, cx: &mut Context<Self>) -> Div {
        let Some(p) = self.agents.panels.get(&self.index) else {
            return div();
        };
        let Some(m) = current(p) else {
            return div();
        };
        let used = context(&m);
        let open = self.meter_open;
        div()
            .relative()
            .flex_shrink_0()
            .child(
                row()
                    .id("conversation-usage")
                    .role(Role::Button)
                    .aria_label("Conversation usage")
                    .aria_expanded(open)
                    .test_support()
                    .h(px(ROW))
                    .px_2()
                    .gap(px(6.))
                    .rounded(px(RADIUS))
                    .cursor_pointer()
                    .when(open, |r| r.bg(rgb(SELECTED)))
                    .hover(|r| r.bg(rgb(SELECTED)))
                    .child(match used {
                        Some(n) => row().gap(px(6.)).child(bar(used).w(px(24.))).child(figures(
                            format!("{n:.0}%"),
                            if n >= 80. { tone(n) } else { MUTED },
                        )),
                        None => row().child(icon(IconName::Gauge, 14., MUTED)),
                    })
                    .when(!open, |r| {
                        let hint = match used {
                            Some(n) => format!("{n:.0}% of the context window used"),
                            None => "Conversation usage".into(),
                        };
                        r.tooltip(move |w, cx| Tooltip::new(hint.clone()).build(w, cx))
                    })
                    .on_click(cx.listener(|this, event, w, cx| {
                        if !this.just_shut(event) {
                            this.toggle_meter(w, cx)
                        }
                    })),
            )
            .when(open, |el| {
                el.child(
                    deferred(
                        div()
                            .absolute()
                            .bottom(px(ROW + 6.))
                            .right_0()
                            .child(appear("meter-in", self.meter(&m, p.meter_at.is_some(), cx))),
                    )
                    .with_priority(2),
                )
            })
    }

    fn meter(&self, m: &Metrics, live: bool, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let total = &m.total;
        let used = context(m);
        surface()
            .id("conversation-meter")
            .test_support()
            .w(px(280.))
            .p_3()
            .on_mouse_down_out(cx.listener(|this, event, _, cx| this.shut(event, cx)))
            .child(
                row()
                    .h(px(24.))
                    .child(text("Context", UI, INK).flex_1())
                    .child(
                        figures(
                            format!(
                                "{} of {}",
                                number(total.context_used),
                                number(total.context_limit)
                            ),
                            INK,
                        )
                        .text_size(px(UI)),
                    ),
            )
            .when(used.is_some(), |el| el.child(bar(used).w_full().my_1()))
            .child(data("Compactions", number(total.compactions)))
            .child(separator().my_2())
            .child(data("Input", exact(total.input)))
            .child(data("Cache reads", exact(total.cached_input)))
            .child(data("Cache writes", exact(total.cache_write)))
            .child(data("Output", exact(total.output)))
            .child(data("Reasoning", exact(total.reasoning_output)))
            .child(data("Total tokens", exact(total.total)))
            .child(separator().my_2())
            .child(data("Turns", exact(Some(m.turns))))
            .child(data(
                if live { "This turn" } else { "Last turn" },
                duration(Some(m.elapsed_ms)),
            ))
            .child(data("First reply", duration(m.first_text_ms)))
            .child(data("Speed", speed(m)))
            .child(
                caption("A dash means the provider has not reported a value. Speed includes tools and approvals.")
                    .pt_2()
                    .line_height(px(17.)),
            )
    }

    fn plan_rows(&self, ix: usize, provider: Provider, cx: &Context<Self>) -> Div {
        let accounts = cx.global::<Accounts>();
        let time = now();
        let mut rows = column().gap_2().child(
            self.account_head(
                provider,
                action(("account-page", ix), "Open plan")
                    .ghost()
                    .text_color(rgb(MUTED))
                    .mr(px(-8.))
                    .on_click(move |_, _, cx| {
                        cx.open_url(match provider {
                            Provider::Codex => "https://chatgpt.com/codex/settings/usage",
                            Provider::Claude => "https://claude.ai/settings/usage",
                            Provider::OpenCode => "https://opencode.ai/console",
                        })
                    }),
            ),
        );
        let mut any = false;
        let mut latest = None;
        for r in accounts.book.for_provider(provider, time) {
            any = true;
            latest = latest.max(Some(r.at));
            let v = &r.value;
            let name = if v.label == format!("{provider:?}") {
                period(v)
            } else {
                format!("{} {}", v.label, period(v))
            };
            rows = rows.child(
                column()
                    .gap(px(6.))
                    .child(
                        row()
                            .child(text(name, UI, BODY).min_w_0().truncate())
                            .child(caption(reset(v, time)).flex_1().min_w_0().truncate())
                            .child(
                                figures(
                                    format!(
                                        "{}{}",
                                        percent(r),
                                        if v.used_percent.is_some() {
                                            " used"
                                        } else {
                                            ""
                                        }
                                    ),
                                    INK,
                                )
                                .text_size(px(UI)),
                            ),
                    )
                    .when(v.used_percent.is_some(), |el| {
                        el.child(bar(v.used_percent).w_full())
                    }),
            );
        }
        let age = latest.map(|at| match (time - at).max(0) {
            0..60 => "just now".to_owned(),
            age @ 60..3600 => format!("{}m ago", age / 60),
            age => format!("{}h ago", age / 3600),
        });
        let wait = (accounts.retry_after[ix] - time).max(0);
        let note = match (accounts.unavailable[ix], age) {
            (true, age) => {
                let last = age.map_or(String::new(), |age| format!("Last report {age}. "));
                let next = if accounts.loading[ix] {
                    "Checking again.".into()
                } else {
                    format!("Next check in {wait}s.")
                };
                Some((format!("{last}{next}"), AMBER))
            }
            (false, Some(age)) => Some((format!("Updated {age}"), MUTED)),
            (false, None) if accounts.loading[ix] => Some(("Reading usage".into(), MUTED)),
            (false, None) => None,
        };
        rows.when(!any && note.is_none(), |r| {
            r.child(caption("No usage reported. Open your plan to check."))
        })
        .when_some(note, |r, (s, color)| r.child(text(s, META, color)))
    }

    fn plans(&self, tall: f32, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let loading = cx.global::<Accounts>().loading.contains(&true);
        let mut list = column()
            .id("accounts")
            .gap_3()
            .max_h(px(tall))
            .overflow_y_scroll();
        for (ix, p) in PROVIDERS.into_iter().enumerate() {
            list = list
                .when(ix > 0, |l| l.child(separator()))
                .child(if self.linked(p, cx) {
                    self.plan_rows(ix, p, cx)
                } else {
                    self.connection(p, "plans", cx)
                });
        }
        surface()
            .id("usage")
            .test_support()
            .w(px(328.))
            .p_3()
            .gap_3()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(|this, event, _, cx| this.shut(event, cx)))
            .child(list)
            .child(separator())
            .child(
                row().justify_end().child(
                    action("refresh-usage", "Refresh")
                        .disabled(loading)
                        .on_click(cx.listener(|this, _, _, cx| {
                            cx.global_mut::<Accounts>().retry_after = [0; COUNT];
                            Self::refresh_usage(&this.tx, None, cx);
                            this.fetch_models(true, cx);
                        })),
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[::core::prelude::v1::test]
    fn provider_push_wins_over_pending_poll_and_turn_end_queues_one_followup() {
        let mut accounts = Accounts {
            enabled: true,
            ..Default::default()
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let quota = |used| {
            vec![Limit {
                provider: Provider::Codex,
                label: "Codex".into(),
                used_percent: Some(used),
                window_minutes: Some(300),
                resets_at: Some(now() + 600),
                status: String::new(),
            }]
        };
        accounts.refresh(&tx, None);
        assert!(matches!(
            rx.try_recv(),
            Ok(Request::ReadLimits(Provider::Codex))
        ));
        assert!(matches!(
            rx.try_recv(),
            Ok(Request::ReadLimits(Provider::Claude))
        ));
        accounts.refresh(&tx, None);
        accounts.refresh(&tx, Some(Provider::Codex));
        accounts.refresh(&tx, Some(Provider::Codex));
        assert!(rx.try_recv().is_err());
        accounts.received(quota(37.), None);
        accounts.received(vec![], Some(Provider::Claude));
        assert_eq!(accounts.unavailable, [false, true, false]);
        let (stale, followup) = accounts.received(quota(12.), Some(Provider::Codex));
        assert!(stale.0.is_empty());
        assert_eq!(followup, Some(Provider::Codex));
        assert_eq!(accounts.book.0[0].value.used_percent, Some(37.));
        accounts.refresh(&tx, followup);
        assert!(matches!(
            rx.try_recv(),
            Ok(Request::ReadLimits(Provider::Codex))
        ));
        assert!(rx.try_recv().is_err());
        accounts.received(quota(39.), Some(Provider::Codex));
        assert_eq!(accounts.book.0[0].value.used_percent, Some(39.));
    }

    #[::core::prelude::v1::test]
    fn missing_report_slows_only_that_client_and_streaming_restores_it() {
        let mut accounts = Accounts {
            enabled: true,
            ..Default::default()
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let quota = Limit {
            provider: Provider::Claude,
            label: "Claude".into(),
            used_percent: Some(24.),
            window_minutes: Some(300),
            resets_at: None,
            status: String::new(),
        };
        accounts.received(vec![quota.clone()], None);
        accounts.received(vec![], Some(Provider::Claude));
        assert!(accounts.unavailable[1]);
        assert_eq!(accounts.book.0[0].value.used_percent, Some(24.));
        assert!(accounts.retry_after[1] > now());
        accounts.refresh(&tx, None);
        assert!(matches!(
            rx.try_recv(),
            Ok(Request::ReadLimits(Provider::Codex))
        ));
        assert!(rx.try_recv().is_err());
        accounts.retry_after[1] = now() - 1;
        accounts.refresh(&tx, Some(Provider::Claude));
        assert!(matches!(
            rx.try_recv(),
            Ok(Request::ReadLimits(Provider::Claude))
        ));
        accounts.received(vec![], Some(Provider::Claude));
        assert!(accounts.retry_after[1] >= now() + 59);
        accounts.received(vec![quota], None);
        assert_eq!(accounts.retry_after[1], 0);
        assert!(!accounts.unavailable[1]);
    }

    #[::core::prelude::v1::test]
    fn live_clock_advances_without_fabricating_token_counts() {
        let mut m = Metrics::default();
        m.start(false);
        m.observe_text("hello");
        let p = Panel {
            metrics: Some(Box::new(m)),
            meter_at: Some(std::time::Instant::now() - Duration::from_secs(2)),
            ..Default::default()
        };
        let live = current(&p).unwrap();
        assert!(live.elapsed_ms >= 2000);
        assert!(speed(&live).ends_with("char/s"));
        assert!(live.total.total.is_none());
        assert!(live.last.output.is_none());
        let stopped = Panel {
            meter_at: None,
            ..p
        };
        assert_eq!(current(&stopped).unwrap().elapsed_ms, 0);
    }
}
