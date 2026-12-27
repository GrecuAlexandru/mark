//! The shared checkout and the selected conversation's last checkpoint are
//! different views. Only a complete, verified turn diff can carry an undo.
use super::*;
use crate::{
    checkout::{Diff, File, Overview, Scope},
    engine::changes::{Query, Response},
};
use uuid::Uuid;

const PAGE: usize = 60;

#[derive(Default)]
pub(super) struct Inspector {
    id: Uuid,
    pending: Option<Uuid>,
    overview: Option<Overview>,
    selected: Option<(String, Scope)>,
    preview: Option<Diff>,
    confirming: bool,
    visible: usize,
    error: Option<String>,
    result: Option<String>,
}

fn printable(s: &str, multiline: bool) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if (c.is_control() && !(multiline && matches!(c, '\n' | '\t')))
            || matches!(c, '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    out
}

fn label(scope: Scope) -> &'static str {
    match scope {
        Scope::Staged => "Staged",
        Scope::Unstaged => "Unstaged",
        Scope::Turn => "This turn",
    }
}

impl Desk {
    pub(super) fn open_git(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.loaded
            || self.project.profile.is_none()
            || self
                .agents
                .panels
                .get(&self.index)
                .is_some_and(|p| p.approval.is_some())
        {
            return;
        }
        let id = Uuid::new_v4();
        self.goal_editor = None;
        self.extensions = Default::default();
        self.finder = None;
        self.agents.confirm = None;
        self.git = Some(Inspector {
            id,
            visible: PAGE,
            ..Default::default()
        });
        self.focus.focus(window, cx);
        self.read_checkout(Query::Overview, cx);
        cx.spawn_in(window, async move |view, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(5)).await;
                if !view
                    .update_in(cx, |this, window, cx| {
                        let Some(state) = &this.git else {
                            return false;
                        };
                        if state.id != id {
                            return false;
                        }
                        if this.front
                            && window.is_window_active()
                            && state.pending.is_none()
                            && state.error.is_none()
                            && state.selected.is_none()
                        {
                            this.read_checkout(Query::Overview, cx);
                        }
                        true
                    })
                    .unwrap_or(false)
                {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn close_git(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(view) = &mut self.git
            && view.confirming
        {
            view.confirming = false;
        } else {
            self.git = None;
            self.restore_focus(window, cx);
        }
        cx.notify();
    }

    fn read_checkout(&mut self, query: Query, cx: &mut Context<Self>) {
        let Some(view) = self.git.as_mut() else {
            return;
        };
        // A newly selected diff supersedes a background status refresh.
        let token = Uuid::new_v4();
        view.confirming = false;
        view.error = None;
        view.pending = Some(token);
        if let Query::Diff(path, scope) = &query {
            view.selected = Some((path.clone(), *scope));
            view.preview = None;
            view.result = None;
        }
        if self
            .tx
            .send(Request::Checkout(self.index, token, query))
            .is_err()
        {
            view.pending = None;
            view.error = Some("The project worker has stopped. Reopen this project.".into());
        }
        cx.notify();
    }

    pub(super) fn checkout_result(
        &mut self,
        token: Uuid,
        response: Result<Response, String>,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = self.git.as_mut().filter(|v| v.pending == Some(token)) else {
            return;
        };
        view.pending = None;
        match response {
            Ok(Response::Overview(info)) => view.overview = Some(info),
            Ok(Response::Diff(diff)) => view.preview = Some(diff),
            Ok(Response::Restored) => {
                view.result =
                    Some("Restored the selected edit. Staged content is unchanged.".into());
                view.preview = None;
                view.selected = None;
                self.read_checkout(Query::Overview, cx);
            }
            Err(error) => {
                view.error = Some(error);
                if let Some(preview) = &mut view.preview {
                    preview.undo = None;
                }
            }
        }
        cx.notify();
    }

    pub(super) fn git_view(&self, cx: &Context<Self>) -> Div {
        let view = self.git.as_ref().unwrap();
        let mut head = row().gap_2();
        if view.selected.is_some() {
            head = head.child(
                tool("git-back", IconName::ChevronLeft, "All changes")
                    .disabled(view.pending.is_some())
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(v) = &mut this.git {
                            v.selected = None;
                            v.preview = None;
                            this.read_checkout(Query::Overview, cx);
                        }
                    })),
            );
        }
        head = head.child(heading("Local changes").flex_shrink_0());
        if let Some(info) = &view.overview {
            head = head.child(icon(IconName::GitFork, 14., MUTED)).child(
                text(printable(&info.branch, false), UI, BODY)
                    .min_w_0()
                    .truncate(),
            );
        }
        head = head
            .child(div().flex_1())
            .child(
                tool("git-refresh", IconName::RefreshCw, "Refresh from disk")
                    .disabled(view.pending.is_some())
                    .on_click(cx.listener(|this, _, _, cx| {
                        let query = this
                            .git
                            .as_ref()
                            .and_then(|v| v.selected.clone())
                            .map_or(Query::Overview, |(p, s)| Query::Diff(p, s));
                        this.read_checkout(query, cx);
                    })),
            )
            .child(
                tool("close-git", IconName::X, "Back to conversation  Esc")
                    .on_click(cx.listener(|this, _, window, cx| this.close_git(window, cx))),
            );
        let mut body = measure().gap_3().pb_5();
        if let Some(error) = &view.error {
            body = body.child(text(printable(error, true), UI, WARN));
        }
        if let Some(result) = &view.result {
            body = body.child(text(result.clone(), UI, BODY));
        }
        if let Some((path, scope)) = &view.selected {
            body = body
                .child(caption(label(*scope)))
                .child(text(printable(path, false), UI, INK).font_family(MONO));
            if let Some(diff) = &view.preview {
                if let Some(reason) = &diff.reason {
                    body = body.child(text(printable(reason, true), UI, AMBER));
                }
                body = body.child(
                    column()
                        .px_3()
                        .py_2()
                        .bg(rgb(WELL))
                        .rounded(px(RADIUS))
                        .w_full()
                        .text_color(rgb(BODY))
                        .text_size(px(CODE))
                        .line_height(px(19.))
                        .font_family(MONO)
                        .child(agent::conversation::patch(
                            "local-diff".into(),
                            &printable(&diff.text, true),
                        )),
                );
                if let Some(receipt) = &diff.undo
                    && *scope == Scope::Turn
                {
                    let receipt = receipt.clone();
                    if view.confirming {
                        body=body.child(text("Restore this file to its pre-turn state? This reverses the complete edit shown above.",UI,INK))
                            .child(row().gap_2().child(action("keep-file","Keep changes").ghost()
                                .on_click(cx.listener(|this,_,_,cx| {
                                    if let Some(view)=&mut this.git {view.confirming=false;cx.notify();}
                                })))
                            .child(action("confirm-undo","Confirm undo").text_color(rgb(WARN))
                                .on_click(cx.listener(move|this,_,_,cx| {
                                    if this.git.as_ref().is_some_and(|v|v.confirming && v.pending.is_none()) {
                                        this.read_checkout(Query::Confirm(receipt.clone()),cx);
                                    }
                                }))));
                    } else {
                        body = body.child(
                            row().child(
                                action("preview-undo", "Undo this edit…")
                                    .disabled(view.pending.is_some())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(v) = &mut this.git {
                                            v.confirming = true;
                                            cx.notify();
                                        }
                                    })),
                            ),
                        );
                    }
                }
            } else if view.pending.is_some() {
                body = body.child(caption("Reading changes…"));
            }
        } else if let Some(info) = &view.overview {
            if let Some(notice) = &info.notice {
                body = body.child(text(printable(notice, true), UI, AMBER));
            }
            if info.files.is_empty() {
                body = body.child(text("No local changes", READ, BODY));
            }
            for (ix, file) in info.files.iter().take(view.visible).enumerate() {
                body = body.child(self.git_file(ix, file, cx));
            }
            if info.files.len() > view.visible {
                body = body.child(action("more-files", "Show more files").ghost().on_click(
                    cx.listener(|this, _, _, cx| {
                        if let Some(view) = &mut this.git {
                            view.visible += PAGE;
                            cx.notify();
                        }
                    }),
                ));
            }
        } else if view.pending.is_some() {
            body = body.child(caption("Reading checkout…"));
        }
        column()
            .size_full()
            .child(measure().py_4().flex_shrink_0().child(head))
            .child(
                div()
                    .id(if view.selected.is_some() {
                        "git-diff-body"
                    } else {
                        "git-body"
                    })
                    .w_full()
                    .min_h_0()
                    .flex_1()
                    .overflow_y_scroll()
                    .child(body),
            )
    }

    fn git_file(&self, ix: usize, file: &File, cx: &Context<Self>) -> Div {
        let path = printable(&file.path, false);
        let mut links = row().gap_1().flex_wrap();
        for (scope, show) in [
            (Scope::Staged, file.staged),
            (Scope::Unstaged, file.unstaged || file.untracked),
            (Scope::Turn, file.since_turn),
        ] {
            if !show {
                continue;
            }
            let target = file.path.clone();
            let title = if scope == Scope::Unstaged && file.untracked {
                "Untracked"
            } else {
                label(scope)
            };
            links = links.child(
                action((title, ix), title)
                    .ghost()
                    .accessibility_label(format!("{title} · {path}"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.read_checkout(Query::Diff(target.clone(), scope), cx);
                    })),
            );
        }
        if file.since_turn {
            let who = file
                .agent
                .as_ref()
                .map_or_else(|| "Unattributed".to_string(), |name| printable(name, false));
            links = links.child(caption(who).min_w_0().truncate());
        }
        column()
            .gap_1()
            .border_b_1()
            .border_color(rgb(LINE))
            .pb_2()
            .child(
                row()
                    .gap_2()
                    .child(text(path, UI, INK).font_family(MONO).min_w_0().flex_1())
                    .child(caption(file.status.clone()).flex_shrink_0()),
            )
            .child(links)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn path_and_diff_do_not_hide_direction_or_line_breaks() {
        assert_eq!(super::printable("a\nb\u{202e}c", false), r"a\nb\u{202e}c");
        assert_eq!(super::printable("a\n\tb\u{1b}", true), "a\n\tb\\u{1b}");
    }
}
