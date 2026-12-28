//! Local search is separate from the composer and never sends input to a provider.
use super::*;
use crate::flow::{Line, Page};
use uuid::Uuid;

pub(super) struct Finder {
    input: Entity<InputState>,
    query: String,
    token: Uuid,
    result: Option<Result<Page, String>>,
    list: ListState,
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
        self.extensions.close_menu();
        self.finder = Some(Finder {
            input,
            query: String::new(),
            token: Uuid::nil(),
            result: Some(Ok(Page::default())),
            list: ListState::new(0, ListAlignment::Top, px(160.)),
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
        let current = f.input.read(cx).value().trim().to_owned();
        // A newly submitted query supersedes the pending read, including
        // the initial empty query. Repeated Enter needn't restart the scan.
        if f.result.is_none() && (direction != 0 || current == f.query) {
            return;
        }
        if direction == 0 || current != f.query {
            f.query = current;
            f.cursors = vec![i64::MAX];
        } else if direction < 0 && f.cursors.len() > 1 {
            f.cursors.pop();
        } else if direction > 0
            && let Some(Ok(Page {
                older: Some(before),
                ..
            })) = &f.result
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
            if let Ok(page) = &result {
                // Include unmeasured hits in the scroll range from the first
                // frame. Actual row heights replace this estimate on layout.
                f.list
                    .reset_with_uniform_height(page.entries.len(), px(72.));
            }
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
        let results = div()
            .id("history-results")
            .test_support()
            .flex_1()
            .min_h_0()
            .w_full();
        let results = if let Some((note, color)) = note {
            results
                .overflow_y_scroll()
                .child(measure().pt_2().pb_6().child(text(note, UI, color).py_2()))
        } else {
            // The previous page stays visible as the next query is typed.
            // Only lay out the rows in and near the viewport, as in the thread.
            let list = f.list.clone();
            let rows = cx.processor(move |this: &mut Self, ix: usize, _, cx| {
                let Some(line) = entries.get(ix) else {
                    return div().into_any_element();
                };
                div()
                    .w_full()
                    .child(
                        measure()
                            .when(ix == 0, |r| r.pt_2())
                            .when(ix + 1 == entries.len(), |r| r.pb_6())
                            .child(this.history_row(line.clone(), token, cx)),
                    )
                    .into_any_element()
            });
            results
                .relative()
                .child(gpui::list(list.clone(), rows).size_full())
                .vertical_scrollbar(&list)
        };
        column()
            .size_full()
            .child(measure().pt_3().flex_shrink_0().child(bar))
            .child(results)
    }

    fn history_row(&mut self, line: Arc<Line>, token: Uuid, cx: &mut Context<Self>) -> Div {
        let content = if matches!(line.kind.as_str(), "user" | "assistant") {
            self.message_line(&line, cx)
        } else {
            self.tool_line(&line, cx)
        };
        column()
            .w_full()
            .flex_shrink_0()
            .when(!line.agent.is_empty(), |r| {
                r.pt_2().child(
                    row()
                        .gap(px(6.))
                        .child(icon(IconName::GitFork, 13., MUTED))
                        .child(caption(line.agent.clone())),
                )
            })
            .child(content)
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
                                let quote = excerpt(&line);
                                this.close_search(window, cx);
                                this.reuse(&quote, window, cx);
                            })),
                    ),
                )
            })
    }
}

/// Only quote the selected line, and keep every line inside the quotation.
/// This remains editable user input, never a project or system instruction.
fn excerpt(line: &Line) -> String {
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
