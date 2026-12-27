//! Inspect exactly the two stills associated with the current revision.
use super::*;

impl Desk {
    pub(super) fn captured_views(&self, p: &Panel, cx: &Context<Self>) -> Div {
        let Some(report) = &p.visual else {
            return div();
        };
        let provider = self.agents.provider(self.index);
        let id = report.ids[1].clone();
        let issues = report.issues;
        let mut actions = row()
            .h(px(34.))
            .flex_shrink_0()
            .pl(px(34.))
            .pr(px(5.))
            .gap_1()
            .child(
                text(
                    match issues {
                        0 => "No flags".into(),
                        1 => "1 flag".into(),
                        n => format!("{n} flags"),
                    },
                    13.,
                    if issues == 0 { BODY } else { WARN },
                )
                .mr_1(),
            );
        for (i, label) in ["Desktop", "Mobile"].into_iter().enumerate() {
            actions = actions.child(
                action(format!("view-{i}"), label)
                    .ghost()
                    .tooltip("Open the saved pair inside Mark")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.capture = Some(i);
                        cx.notify();
                    })),
            );
        }
        let ready =
            p.pending.is_none() && !self.busy() && matches!(p.phase, Phase::Ready | Phase::Failed);
        actions.child(div().flex_1()).when(ready,|el|
            el.child(action("send-visual", format!("Send 2 views to {provider:?}")).ghost()
                .tooltip("Send both screenshots and the report to the selected model for a separate read-only review")
                .on_click(cx.listener(move|this,_,_,cx|{ this.command(Action::AnalyzeVisual(id.clone(),provider),cx); }))))
    }
    pub(super) fn capture_view(&self, ix: usize, window: &Window, cx: &Context<Self>) -> Div {
        let Some(report) = self
            .agents
            .panels
            .get(&self.index)
            .and_then(|p| p.visual.as_ref())
        else {
            return div();
        };
        let mut tabs = row()
            .gap_2()
            .flex_shrink_0()
            .child(title("Visual review"))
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
        let notes = report.notes(ix).into_iter().map(|s| text(s, 13., BODY));
        let viewport = chrome::content_size(window);
        let ratio = if ix == 0 { 2608. / 854. } else { 798. / 866. };
        let height = (viewport.height - px(161. + chrome::HEIGHT))
            .min((viewport.width - px(48.)) / ratio)
            .max(px(40.));
        let width = height * ratio;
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
                        this.capture = None;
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
                    .child(img(report.images[ix].clone()).w(width).h(height)),
            )
            .child(column().flex_shrink_0().gap_1().children(notes))
    }
}
