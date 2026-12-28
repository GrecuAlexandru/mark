//! Discovery is explicit, off the UI thread, and limited to the trusted
//! profile. Selecting an entry does not run code or save an authorization.
use super::*;
use crate::extensions::{Entry, Selection};
use uuid::Uuid;

#[derive(Default)]
pub(super) struct Picker {
    menu: Option<Menu>,
    selected: Option<Selection>,
}

struct Menu {
    token: Uuid,
    provider: Provider,
    result: Option<Result<Vec<Entry>, String>>,
    cursor: usize,
    scroll: ScrollHandle,
}

impl Picker {
    pub(super) fn close_menu(&mut self) {
        self.menu = None;
    }
    pub(super) fn showing(&self) -> bool {
        self.menu.is_some()
    }
}

impl Desk {
    pub(super) fn open_extensions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(profile) = self.project.profile.as_ref() else {
            return;
        };
        if !self.loaded
            || self.view_only()
            || !self.may_choose_model()
            || self
                .agents
                .panels
                .get(&self.index)
                .is_some_and(|p| p.approval.is_some())
        {
            return;
        }
        let token = Uuid::new_v4();
        let provider = self.agents.provider(self.index);
        let config = profile.extensions.clone();
        let authority = self.project.profile_source();
        let checkout = self.project.checkout();
        let root = profile.root.clone();
        self.extensions.menu = Some(Menu {
            token,
            provider,
            result: None,
            cursor: 0,
            scroll: ScrollHandle::new(),
        });
        self.goal_editor = None;
        self.finder = None;
        self.git = None;
        self.agents.confirm = None;
        self.focus.focus(window, cx);
        let task = cx.background_executor().spawn(async move {
            (|| {
                if let Some(checkout) = checkout {
                    checkout.verify(&root)?;
                }
                if let Some(authority) = authority {
                    authority.verify()?;
                }
                crate::extensions::discover(&root, provider, &config)
            })()
            .map_err(|e| format!("{e:#}"))
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |this, _, cx| {
                if let Some(menu) = this.extensions.menu.as_mut().filter(|v| v.token == token) {
                    if let Ok(entries) = &result {
                        menu.cursor = entries
                            .iter()
                            .position(|v| v.selection.is_some())
                            .unwrap_or_default();
                    }
                    menu.result = Some(result);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn close_extensions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.extensions.menu = None;
        self.focus_composer(window, cx);
        cx.notify();
    }

    fn select_extension(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let selection = self
            .extensions
            .menu
            .as_ref()
            .filter(|m| m.provider == self.agents.provider(self.index))
            .and_then(|m| m.result.as_ref()?.as_ref().ok()?.get(ix)?.selection.clone());
        if let Some(selection) = selection {
            self.extensions.selected = Some(selection);
            self.close_extensions(window, cx);
        }
    }

    pub(super) fn extension_key(
        &mut self,
        key: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(menu) = self.extensions.menu.as_mut() else {
            return false;
        };
        match key.key.as_str() {
            "escape" => self.close_extensions(window, cx),
            "enter" => {
                let ix = menu.cursor;
                self.select_extension(ix, window, cx);
            }
            "up" | "down" => {
                if let Some(Ok(entries)) = &menu.result {
                    let ix = menu.cursor;
                    let next = if key.key == "down" {
                        (ix + 1..entries.len()).find(|&n| entries[n].selection.is_some())
                    } else {
                        (0..ix).rev().find(|&n| entries[n].selection.is_some())
                    };
                    if let Some(n) = next {
                        menu.cursor = n;
                        menu.scroll.scroll_to_item(n);
                        cx.notify();
                    }
                }
            }
            _ => return false,
        }
        true
    }

    pub(super) fn extensions_view(&self, cx: &Context<Self>) -> Div {
        let menu = self.extensions.menu.as_ref().unwrap();
        let mut content = measure().py_4().gap_3().min_h_0().flex_1().child(
            row()
                .gap_2()
                .child(heading("Extensions"))
                .child(caption(agent::provider_name(menu.provider)))
                .child(div().flex_1())
                .child(
                    tool(
                        "reload-extensions",
                        IconName::RefreshCw,
                        "Rescan allowed extensions",
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.open_extensions(window, cx))),
                )
                .child(
                    tool("close-extensions", IconName::X, "Back to conversation  Esc").on_click(
                        cx.listener(|this, _, window, cx| this.close_extensions(window, cx)),
                    ),
                ),
        );
        match &menu.result {
            None => content = content.child(caption("Checking extensions…")),
            Some(Err(e)) => content = content.child(text(e.clone(), UI, WARN)),
            Some(Ok(entries)) => {
                if entries.iter().any(|e| e.selection.is_some()) {
                    content=content.child(text("Choose one extension for your next message. Sending may start its local server.",UI,BODY));
                }
                let mut rows = div()
                    .id("extension-rows")
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&menu.scroll);
                let interactive = self
                    .project
                    .profile
                    .as_ref()
                    .is_some_and(|p| p.agents.ask_for_permissions);
                for (ix, entry) in entries.iter().enumerate() {
                    let detail = entry.description(interactive);
                    let allowed = entry.selection.is_some();
                    let mut line = column()
                        .id(("extension", ix))
                        .w_full()
                        .px_3()
                        .py_2()
                        .gap_1()
                        .rounded(px(RADIUS))
                        .aria_label(entry.title.clone())
                        .aria_description(detail.clone())
                        .test_support()
                        .child(
                            row()
                                .gap_2()
                                .child(text(entry.title.clone(), READ, INK).min_w_0().truncate())
                                .child(caption(entry.kind.clone()).flex_shrink_0()),
                        )
                        .child(text(detail, UI, BODY));
                    if allowed {
                        line = line
                            .role(Role::Button)
                            .cursor_pointer()
                            .aria_selected(menu.cursor == ix)
                            .when(menu.cursor == ix, |r| r.bg(rgb(SELECTED)))
                            .hover(|r| r.bg(rgb(HOVER)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.select_extension(ix, window, cx)
                            }));
                    }
                    rows = rows.child(line);
                }
                content = content.child(rows);
            }
        }
        column().size_full().child(content)
    }

    pub(super) fn extension_link(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let selection = self.extensions.selected.as_ref()?;
        Some(
            row()
                .gap_2()
                .px_3()
                .pt_1()
                .child(caption("Next message"))
                .child(
                    text(selection.title(), UI, INK)
                        .flex_1()
                        .min_w_0()
                        .truncate(),
                )
                .child(
                    tool("clear-extension", IconName::X, "Remove extension").on_click(cx.listener(
                        |this, _, window, cx| {
                            this.extensions.selected = None;
                            this.focus_composer(window, cx);
                            cx.notify();
                        },
                    )),
                )
                .into_any_element(),
        )
    }

    pub(super) fn request_with_extension(&mut self, action: Action, cx: &App) -> Request {
        // Queues, steers, bare Resume, goals and analysis cannot inherit a
        // tool from the composer, even if they run before the next message.
        let message = matches!(&action,Action::Chat(_,s)|Action::Create(_,s)|Action::Continue(_,s)|Action::Resume(s) if !s.trim().is_empty());
        let reviewer = self.reviewer_owner(&action, cx);
        let mut request = self.model_request(action, cx);
        if message && let Some(selection) = self.extensions.selected.take() {
            let wrap = |a| Action::WithExtension(Box::new((a, selection)));
            request = match request {
                Request::Flow(i, a) => Request::Flow(i, wrap(a)),
                Request::ModelFlow(i, c, a) => Request::ModelFlow(i, c, wrap(a)),
                _ => unreachable!("Only flows carry a composer message"),
            };
        } else if matches!(
            &request,
            Request::Flow(
                _,
                Action::Resume(_) | Action::New | Action::Stop | Action::Goal(..)
            ) | Request::ModelFlow(_, _, Action::Resume(_) | Action::Goal(..))
        ) {
            self.extensions.selected = None;
        }
        if let Some(owner) = reviewer {
            let wrap = |action| Action::WithReviewer(owner, Box::new(action));
            request = match request {
                Request::Flow(i, a) => Request::Flow(i, wrap(a)),
                Request::ModelFlow(i, c, a) => Request::ModelFlow(i, c, wrap(a)),
                _ => unreachable!("Only conversation actions carry a reviewer"),
            };
        }
        request
    }
}
