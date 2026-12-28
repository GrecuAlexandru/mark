//! Choices are tied to the exact pair the owner compared. A live review
//! belongs to its original conversation even if the owner switches chats.
use super::*;
use crate::design::Summary;

#[derive(Default)]
pub(super) struct Designs {
    pub(super) open: bool,
    pub(super) review: Option<String>,
    confirm: Option<Summary>,
    pending: Option<(usize, String)>,
}

impl Designs {
    pub(super) fn close(&mut self) {
        self.open = false;
        self.confirm = None;
    }
}

impl Desk {
    fn pairs(&self) -> &[Summary] {
        self.agents
            .panels
            .get(&self.index)
            .map_or(&[], |p| &p.designs)
    }

    fn design_idle(&self) -> bool {
        self.loaded
            && self.submitting.is_empty()
            && !self
                .agents
                .panels
                .values()
                .any(|p| agent::active(p.phase) || p.goal_running)
    }

    fn reviewing(&self, pair: &Summary) -> bool {
        self.review_owner == Some(self.index)
            && self.designs.review.as_deref() == Some(pair.id.as_str())
    }

    fn can_choose(&self, pair: &Summary) -> bool {
        self.front
            && self.designs.open
            && self.designs.pending.is_none()
            && self.agents.confirm.is_none()
            && self.design_idle()
            && !self.view_only()
            && pair.kept.is_none()
            && pair.reviewed
            && (!self.busy()
                || (self.reviewing(pair)
                    && matches!(&self.state, State::Live(ids) if *ids == pair.ids)))
    }

    pub(super) fn receive_designs(&mut self, i: usize, panel: &Panel) {
        if let Some((owner, id)) = &self.designs.pending
            && *owner == i
            && (panel.problem
                || !panel
                    .designs
                    .iter()
                    .any(|p| &p.id == id && p.kept.is_none()))
        {
            self.designs.pending = None;
        }
        if i == self.index && (panel.designs.is_empty() || panel.approval.is_some()) {
            self.designs.close();
        } else if agent::active(panel.phase)
            || panel.goal_running
            || (i == self.index
                && self
                    .designs
                    .confirm
                    .as_ref()
                    .is_some_and(|p| !panel.designs.contains(p)))
        {
            self.designs.confirm = None;
        }
    }

    pub(super) fn leave_designs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.designs.confirm.take().is_none() {
            self.designs.close();
            self.focus_composer(window, cx);
        }
        cx.notify();
    }

    pub(super) fn designs_link(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let pairs = self.pairs();
        if pairs.is_empty() {
            return None;
        }
        let count = pairs.iter().filter(|p| p.kept.is_none()).count();
        let notice = if pairs.iter().any(|p| self.reviewing(p)) {
            match self.state {
                State::Loading(_) => "Preparing review".to_owned(),
                State::Live(_) => "Open in Chromium".to_owned(),
                State::Closing => "Closing review".to_owned(),
                State::Error(_) => "Review failed".to_owned(),
                _ => String::new(),
            }
        } else if count > 0 {
            format!("{count} to choose")
        } else {
            agent::count_label(pairs.len(), "choice")
        };
        let label = if count > 0 {
            "Compare designs"
        } else {
            "Design choices"
        };
        Some(
            item("open-designs", label, false)
                .test_support()
                .child(icon(IconName::Image, 14., MUTED))
                .child(text(label, UI, INK))
                .child(caption("Astra and Opus").flex_1().min_w_0().truncate())
                .child(caption(notice))
                .child(icon(IconName::ChevronRight, 12., MUTED))
                .on_click(cx.listener(|this, _, window, cx| {
                    if !this.pairs().is_empty() && this.agents.confirm.is_none() {
                        this.designs.open = true;
                        this.focus.focus(window, cx);
                        cx.notify();
                    }
                }))
                .into_any_element(),
        )
    }

    fn review_design(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.designs.open || !self.front || self.designs.pending.is_some() {
            return;
        }
        let Some(pair) = self.pairs().iter().find(|p| p.id == id) else {
            return;
        };
        if self.busy() {
            if self.reviewing(pair) {
                self.toggle(cx);
            }
            return;
        }
        self.designs.review = Some(id.to_owned());
        self.review_owner = Some(self.index);
        self.frozen_pair = None;
        self.state = State::Loading("Preparing both designs".into());
        if self
            .tx
            .send(Request::ReviewDesign(self.index, id.to_owned()))
            .is_err()
        {
            self.state = State::Error("The review worker closed.".into());
        }
        cx.notify();
    }

    fn choose_design(&mut self, id: &str, opus: bool, confirmed: bool, cx: &mut Context<Self>) {
        let Some(pair) = self.pairs().iter().find(|p| p.id == id) else {
            return;
        };
        if !self.can_choose(pair) {
            return;
        }
        if opus && !confirmed {
            self.designs.confirm = Some(pair.clone());
        } else {
            if (opus && self.designs.confirm.as_ref() != Some(pair))
                || (!opus && self.designs.confirm.is_some())
            {
                return;
            }
            self.designs.confirm = None;
            if self
                .tx
                .send(Request::KeepDesign(self.index, id.to_owned(), opus))
                .is_ok()
            {
                self.designs.pending = Some((self.index, id.to_owned()));
            } else {
                self.agents.error =
                    Some("The worker closed. Reopen Mark to save your choice.".into());
            }
        }
        cx.notify();
    }

    pub(super) fn designs_view(&self, cx: &Context<Self>) -> Div {
        if let Some(pair) = &self.designs.confirm {
            return self.confirm_design(pair, cx);
        }
        let explanation = "Compare both designs in Chromium. Keep Astra’s version A to leave your files unchanged, or review and apply Opus’s version B.";
        let mut content =
            measure()
                .gap_3()
                .py_5()
                .child(row().child(heading("Designs")).child(div().flex_1()).child(
                    tool("close-designs", IconName::X, "Back to conversation  Esc").on_click(
                        cx.listener(|this, _, window, cx| this.leave_designs(window, cx)),
                    ),
                ))
                .child(text(explanation, UI, BODY).line_height(px(20.)));
        if let Some(p) = self.agents.panels.get(&self.index).filter(|p| p.problem) {
            content = content.child(text(p.status.clone(), UI, WARN));
        }
        if let Some(error) = &self.agents.error {
            content = content.child(text(error.clone(), UI, WARN));
        }
        if !self.design_idle() {
            content = content.child(caption(
                "You can compare now. Choose a design when work in this project stops.",
            ));
        }
        if self.busy() && self.review_owner != Some(self.index) {
            content = content.child(caption(
                "Close the current review before opening another comparison.",
            ));
        }
        for history in [false, true] {
            let mut rows = self
                .pairs()
                .iter()
                .enumerate()
                .filter(|(_, p)| p.kept.is_some() == history)
                .peekable();
            if history && rows.peek().is_some() {
                content = content.child(title("Previous choices").pt_2());
            }
            for (i, pair) in rows {
                content = content.child(self.design_row(i, pair, cx));
            }
        }
        column().size_full().child(
            div()
                .id("designs-scroll")
                .size_full()
                .overflow_y_scroll()
                .child(content),
        )
    }

    fn design_row(&self, i: usize, pair: &Summary, cx: &Context<Self>) -> Div {
        let here = self.reviewing(pair);
        let pending = self
            .designs
            .pending
            .as_ref()
            .is_some_and(|(owner, id)| *owner == self.index && *id == pair.id);
        let result = match pair.kept {
            _ if pending => "Saving choice…",
            Some(true) => "Kept B · Opus",
            Some(false) => "Kept A · Astra",
            None if pair.reviewed => "Compared",
            None => "Ready to compare",
        };
        let review = match self.state {
            State::Loading(_) if here => "Cancel",
            State::Live(_) if here => "Stop review",
            State::Closing if here => "Closing…",
            _ => "Compare",
        };
        let id = pair.id.clone();
        let mut controls = row().flex_wrap().gap_2().child(
            action(("compare-design", i), review)
                .when(!pair.reviewed && !self.busy(), |b| b.primary())
                .disabled(
                    self.designs.pending.is_some()
                        || matches!(self.state, State::Closing)
                        || (self.busy() && !here),
                )
                .tooltip("Open the two designs side by side in Chromium")
                .on_click(cx.listener(move |this, _, _, cx| this.review_design(&id, cx))),
        );
        if pair.kept.is_none() && pair.reviewed {
            for (opus, name, label) in [
                (false, "keep-astra", "Keep A · Astra"),
                (true, "keep-opus", "Keep B · Opus…"),
            ] {
                let id = pair.id.clone();
                controls = controls.child(
                    action((name, i), label)
                        .disabled(!self.can_choose(pair))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.choose_design(&id, opus, false, cx)
                        })),
                );
            }
        }
        let mut body = column()
            .gap_2()
            .pt_2()
            .pb_3()
            .border_t_1()
            .border_color(rgb(LINE))
            .child(
                row()
                    .child(title(pair.slug.clone()).min_w_0().flex_1().truncate())
                    .child(caption(result)),
            )
            .child(design_paths(pair))
            .child(controls);
        if here {
            body = match &self.state {
                State::Error(error) => body.child(text(error.clone(), UI, WARN)),
                State::Loading(status) => body.child(caption(status.clone())),
                State::Live(_) => body.child(caption("Open in Chromium")),
                _ => body,
            };
        }
        body
    }

    fn confirm_design(&self, pair: &Summary, cx: &Context<Self>) -> Div {
        let id = pair.id.clone();
        let content = measure().gap_3().py_5()
            .child(heading(format!("Apply Opus’s design for {}?", pair.slug)))
            .child(text("This writes version B to the local checkout. Review the affected paths before applying.", UI, BODY).line_height(px(20.)))
            .child(design_paths(pair))
            .child(row().justify_end()
                .child(action("cancel-opus","Cancel").ghost().on_click(cx.listener(|this, _, window, cx| this.leave_designs(window, cx))))
                .child(action("apply-opus","Apply B · Opus").primary().disabled(!self.can_choose(pair))
                    .on_click(cx.listener(move |this, _, _, cx| this.choose_design(&id, true, true, cx)))));
        column().size_full().child(
            div()
                .id("design-confirmation")
                .size_full()
                .overflow_y_scroll()
                .child(content),
        )
    }
}

fn design_paths(pair: &Summary) -> Div {
    column().gap_1().children(pair.files.iter().map(|path| {
        text(path.clone(), CODE, BODY)
            .font_family(MONO)
            .line_height(px(18.))
    }))
}
