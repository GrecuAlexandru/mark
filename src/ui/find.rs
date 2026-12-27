//! Local search is separate from the composer and never sends input to a provider.
use super::*;
use crate::flow::Page;
use uuid::Uuid;

pub(super) struct Finder {
    input: Entity<InputState>,
    query: String,
    token: Uuid,
    result: Option<Result<Page, String>>,
    cursors: Vec<i64>,
}

impl Desk {
    pub(super) fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self
            .agents
            .panels
            .get(&self.index)
            .is_some_and(|p| p.approval.is_none() && !p.timeline.is_empty())
        {
            return;
        }
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Find messages, commands and output")
        });
        cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.find_page(0, cx);
            }
        })
        .detach();
        input.update(cx, |field, cx| field.focus(window, cx));
        self.git = None;
        self.goal_editor = None;
        self.extensions = Default::default();
        self.finder = Some(Finder {
            input,
            query: String::new(),
            token: Uuid::nil(),
            result: Some(Ok(Page::default())),
            cursors: Vec::new(),
        });
        self.find_page(0, cx);
    }

    pub(super) fn close_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The conversation kept its own position.
        self.finder = None;
        self.focus_composer(window, cx);
        cx.notify();
    }

    fn find_page(&mut self, direction: i8, cx: &mut Context<Self>) {
        let Some(f) = &mut self.finder else {
            return;
        };
        let Some(result) = &f.result else {
            return;
        };
        let current = f.input.read(cx).value().trim().to_owned();
        if direction == 0 || current != f.query {
            f.query = current;
            f.cursors = vec![i64::MAX];
        } else if direction < 0 && f.cursors.len() > 1 {
            f.cursors.pop();
        } else if direction > 0
            && let Ok(Page {
                older: Some(before),
                ..
            }) = result
        {
            f.cursors.push(*before);
        } else {
            return;
        }
        f.token = Uuid::new_v4();
        f.result = None;
        if self
            .tx
            .send(Request::Search(
                self.index,
                f.token,
                f.query.clone(),
                *f.cursors.last().unwrap(),
            ))
            .is_err()
        {
            f.result = Some(Err("Workspace closed. Reopen Mark to search.".into()));
        }
        cx.notify();
    }

    pub(super) fn found(&mut self, token: Uuid, result: Result<Page, String>) {
        if let Some(f) = &mut self.finder
            && f.token == token
        {
            f.result = Some(result);
        }
    }

    pub(super) fn search_view(&mut self, cx: &mut Context<Self>) -> Div {
        let Some(f) = &self.finder else {
            return div();
        };
        let (page, token) = (f.cursors.len(), f.token);
        let input = Input::new(&f.input)
            .appearance(false)
            .px_0()
            .text_size(px(READ))
            .id("history-query")
            .aria_label("Search saved conversation");
        let (entries, older, note) = match &f.result {
            None => (Vec::new(), false, Some(("Searching".to_owned(), MUTED))),
            Some(Err(error)) => (Vec::new(), false, Some((error.clone(), WARN))),
            Some(Ok(found)) => (
                found.entries.clone(),
                found.older.is_some(),
                found
                    .entries
                    .is_empty()
                    .then(|| ("Nothing found".to_owned(), MUTED)),
            ),
        };
        let bar = row()
            .h(px(40.))
            .flex_shrink_0()
            .pl_3()
            .pr(px(6.))
            .rounded(px(RADIUS_L))
            .border_1()
            .border_color(rgb(EDGE))
            .bg(rgb(RAISED))
            .child(icon(IconName::Search, 14., MUTED))
            .child(div().min_w_0().flex_1().child(input))
            .when(page > 1 || older, |r| {
                r.child(figures(format!("Page {page}"), MUTED))
                    .child(
                        tool("newer", IconName::ChevronUp, "Newer results")
                            .disabled(page < 2)
                            .on_click(cx.listener(|this, _, _, cx| this.find_page(-1, cx))),
                    )
                    .child(
                        tool("older", IconName::ChevronDown, "Older results")
                            .disabled(!older)
                            .on_click(cx.listener(|this, _, _, cx| this.find_page(1, cx))),
                    )
            })
            .child(
                tool("back-to-thread", IconName::X, "Back to conversation  Esc")
                    .on_click(cx.listener(|this, _, window, cx| this.close_search(window, cx))),
            );
        let mut results = measure().pt_2().pb_6();
        if let Some((note, color)) = note {
            results = results.child(text(note, UI, color).py_2());
        }
        for line in entries {
            let from = line.agent.clone();
            let row_ = if matches!(line.kind.as_str(), "user" | "assistant") {
                self.message_line(&line, cx)
            } else {
                self.tool_line(&line, cx)
            };
            let quoted = line.clone();
            results = results.child(
                column()
                    .w_full()
                    .flex_shrink_0()
                    .when(!from.is_empty(), |r| {
                        r.pt_2().child(
                            row()
                                .gap(px(6.))
                                .child(icon(IconName::GitFork, 13., MUTED))
                                .child(caption(from)),
                        )
                    })
                    .child(row_)
                    .when(!line.text.is_empty() && !self.view_only(), |r| {
                        r.child(
                            row().justify_end().child(
                                action(format!("quote-{}", line.key), "Quote in reply")
                                    .ghost()
                                    .tooltip("Insert an editable excerpt of up to 2,000 characters")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        if this.finder.as_ref().is_none_or(|f| f.token != token) {
                                            return;
                                        }
                                        let quote = excerpt(&quoted);
                                        this.close_search(window, cx);
                                        this.reuse(&quote, window, cx);
                                    })),
                            ),
                        )
                    }),
            );
        }
        column()
            .size_full()
            .child(measure().pt_3().flex_shrink_0().child(bar))
            .child(
                div()
                    .id(format!("search-{token}"))
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .child(results),
            )
    }
}

/// Only quote the selected line, and keep every line inside the quotation.
/// This remains editable user input, never a project or system instruction.
fn excerpt(line: &crate::flow::Line) -> String {
    let count = line.text.chars().take(2001).count();
    let body = line.text.chars().take(2000).collect::<String>();
    let quote = body
        .lines()
        .map(|s| format!("> {s}"))
        .collect::<Vec<_>>()
        .join("\n");
    let end = if count > 2000 { "\n> …" } else { "" };
    format!("Earlier conversation excerpt\n{quote}{end}\n")
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn older_text_is_bounded_and_remains_quoted() {
    let quote = excerpt(&crate::flow::Line {
        text: format!("hello\n\n{}", "✓".repeat(2200)),
        ..Default::default()
    });
    assert!(quote.ends_with("> …\n"));
    assert!(quote.lines().skip(1).all(|s| s.starts_with("> ")));
    assert_eq!(quote.matches('✓').count(), 1993);
}
