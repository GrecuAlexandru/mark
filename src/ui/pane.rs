//! Regions of one Desk that repaint on their own. Any change to the Desk
//! refreshes all of them. A streamed token or a ticking clock refreshes only
//! the region showing it, and the others reuse their last frame.
use super::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Region {
    /// Projects, conversations and components.
    Rail,
    /// The open conversation or component page.
    Stream,
    /// Account limits in the title bar.
    Usage,
}

pub(super) struct Pane {
    desk: WeakEntity<Desk>,
    region: Region,
    #[cfg(test)]
    pub(super) frames: usize,
}

impl Pane {
    fn new(region: Region, desk: &Entity<Desk>, cx: &mut App) -> Entity<Self> {
        cx.new(|cx| {
            cx.observe(desk, |_, _, cx| cx.notify()).detach();
            if region == Region::Usage {
                cx.observe_global::<insights::Accounts>(|_, cx| cx.notify())
                    .detach();
                cx.observe_global::<accounts::Logins>(|_, cx| cx.notify())
                    .detach();
            }
            Self {
                desk: desk.downgrade(),
                region,
                #[cfg(test)]
                frames: 0,
            }
        })
    }
}

impl Render for Pane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.frames += 1;
        }
        let region = self.region;
        self.desk
            .update(cx, |desk, cx| match region {
                Region::Rail => desk.sidebar(window, cx).into_any_element(),
                Region::Stream => desk.stream(window, cx).into_any_element(),
                Region::Usage => desk.usage_button(window, cx).into_any_element(),
            })
            .unwrap_or_else(|_| div().into_any_element())
    }
}

pub(super) struct Panes {
    pub(super) rail: Entity<Pane>,
    pub(super) stream: Entity<Pane>,
    pub(super) usage: Entity<Pane>,
}

impl Panes {
    pub(super) fn new(cx: &mut Context<Desk>) -> Self {
        let desk = cx.entity();
        Self {
            rail: Pane::new(Region::Rail, &desk, cx),
            stream: Pane::new(Region::Stream, &desk, cx),
            usage: Pane::new(Region::Usage, &desk, cx),
        }
    }
    pub(super) fn refresh(&self, region: Region, cx: &mut App) {
        let pane = match region {
            Region::Rail => &self.rail,
            Region::Stream => &self.stream,
            Region::Usage => &self.usage,
        };
        pane.update(cx, |_, cx| cx.notify());
    }
}

/// A region that fills the space its parent reserves for it.
pub(super) fn filled(pane: &Entity<Pane>) -> impl IntoElement + use<> {
    pane.clone().cached(StyleRefinement::default().size_full())
}
