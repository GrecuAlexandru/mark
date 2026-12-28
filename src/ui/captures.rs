//! Inspect the two stills and the measured interactions for a revision pair.
use super::*;

impl Desk {
    pub(super) fn dismiss_capture(&mut self) {
        self.capture = None;
        self.evidence = None;
        self.capture_request = None;
    }

    pub(super) fn open_evidence(&mut self, key: String, ix: usize, cx: &mut Context<Self>) {
        let token = uuid::Uuid::new_v4();
        self.dismiss_capture();
        self.capture_request = Some((token, ix));
        if self
            .tx
            .send(Request::Evidence(self.index, key, token))
            .is_err()
        {
            self.capture_request = None;
            self.agents.error = Some("The project worker has stopped".into());
        }
        cx.notify();
    }

    pub(super) fn received_evidence(
        &mut self,
        token: uuid::Uuid,
        response: Result<Box<crate::visual::Report>, String>,
        cx: &mut Context<Self>,
    ) {
        if let Some((expected, ix)) = self.capture_request
            && token == expected
        {
            self.capture_request = None;
            match response {
                Ok(mut report) => {
                    // Verification runs off the UI thread. A checkout edit or
                    // a newer measurement can arrive before this response.
                    let latest = self
                        .agents
                        .panels
                        .get(&self.index)
                        .and_then(|p| p.visual.as_ref());
                    if latest
                        .is_none_or(|current| current.historical() || current.key() != report.key())
                    {
                        report.mark_stale();
                    }
                    self.evidence = Some(report);
                    self.capture = Some(ix);
                }
                Err(error) => self.agents.error = Some(error),
            }
            cx.notify();
        }
    }

    pub(super) fn captured_views(&self, p: &Panel, cx: &Context<Self>) -> Div {
        let Some(report) = &p.visual else {
            return div();
        };
        let provider = self.agents.provider(self.index);
        let id = report.ids[1].clone();
        let historical = report.historical();
        let (status, color) = match (historical, report.issues) {
            (true, _) => ("Historical".into(), AMBER),
            (_, 0) => ("No flags".into(), BODY),
            (_, 1) => ("1 flag".into(), WARN),
            (_, n) => (format!("{n} flags"), WARN),
        };
        let mut actions = row()
            .h(px(34.))
            .flex_shrink_0()
            .pl(px(34.))
            .pr(px(5.))
            .gap_1()
            .child(text(status, 13., color).mr_1());
        for (i, label) in ["Desktop", "Mobile"].into_iter().enumerate() {
            let key = report.key();
            actions = actions.child(
                action(format!("view-{i}"), label)
                    .ghost()
                    .tooltip("Open the saved pair inside Mark")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_evidence(key.clone(), i, cx);
                    })),
            );
        }
        let ready = !historical
            && p.pending.is_none()
            && !self.busy()
            && matches!(p.phase, Phase::Ready | Phase::Failed);
        let supported = self.supports_views(provider, cx);
        actions.child(div().flex_1()).when(ready && !supported,|el| el.child(
            caption("Choose an image model").mr_1()
        )).when(ready && supported,|el|
            el.child(action("send-visual", format!("Send 2 views to {provider:?}")).ghost()
                .tooltip("Send both screenshots and the report to the selected model for a separate read-only review")
                .on_click(cx.listener(move|this,_,_,cx|{ this.command(Action::AnalyzeVisual(id.clone(),provider),cx); }))))
    }
    pub(super) fn capture_view(&self, ix: usize, window: &Window, cx: &Context<Self>) -> Div {
        let Some(report) = self.evidence.as_ref() else {
            return div();
        };
        let mut tabs = row()
            .gap_2()
            .flex_shrink_0()
            .child(title("Visual review"))
            .when(report.historical(), |row| {
                row.child(text("Historical", META, AMBER))
            })
            .child(div().flex_1());
        for (i, size) in ["Desktop  ·  1280 × 800", "Mobile  ·  375 × 812"]
            .into_iter()
            .enumerate()
        {
            tabs = tabs.child(
                action(format!("capture-{i}"), size)
                    .ghost()
                    .when(i == ix, |b| b.bg(rgb(SELECTED)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.capture = Some(i);
                        cx.notify();
                    })),
            );
        }
        let notes = report.notes(ix).into_iter().map(|s| {
            text(s, 13., BODY)
                .w_full()
                .flex_shrink_0()
                .line_height(px(19.))
        });
        let viewport = chrome::content_size(window);
        let notes_height = (viewport.height * 0.3).min(px(176.));
        let ratio = if ix == 0 { 2608. / 854. } else { 798. / 866. };
        let height = (viewport.height - px(104. + chrome::HEIGHT) - notes_height)
            .min((viewport.width - px(48.)) / ratio)
            .max(px(40.));
        let width = height * ratio;
        let picture = report.images[ix].clone();
        column()
            .absolute()
            .inset_0()
            .bg(rgb(BASE))
            .occlude()
            .gap_3()
            .p_5()
            .child(tabs.child(div().flex_1()).child(
                tool("close-capture", IconName::X, "Close  Esc").on_click(cx.listener(
                    |this, _, _, cx| {
                        this.dismiss_capture();
                        cx.notify();
                    },
                )),
            ))
            .child(
                div()
                    .min_h_0()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .id("capture-picture")
                            .test_support()
                            .child(img(picture.clone()).w(width).h(height))
                            .w(width)
                            .h(height)
                            .cursor_pointer()
                            .tooltip(|window, cx| Tooltip::new("Open and zoom").build(window, cx))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if this.capture == Some(ix)
                                    && this
                                        .evidence
                                        .as_ref()
                                        .is_some_and(|report| report.images[ix] == picture)
                                {
                                    this.open_picture(picture.clone(), cx);
                                }
                            })),
                    ),
            )
            .child(
                column()
                    .id("capture-notes")
                    .flex_shrink_0()
                    .max_h(notes_height)
                    .overflow_y_scroll()
                    .gap_1()
                    .children(notes),
            )
    }
}
