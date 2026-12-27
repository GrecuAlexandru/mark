//! Sizes and folds chosen by the person using Mark. Shared by every project
//! and restored before the first frame. Writes never happen on the UI thread.
use super::*;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

const RAIL_MIN: f32 = 208.;
const RAIL_MAX: f32 = 420.;
const RAIL_WIDTH: f32 = 256.;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Saved {
    rail: f32,
    split: Option<f32>,
    collapsed: bool,
    // Project roots whose component catalog is folded away.
    catalogs: BTreeSet<PathBuf>,
    folded: BTreeSet<PathBuf>,
}
impl Default for Saved {
    fn default() -> Self {
        Self {
            rail: RAIL_WIDTH,
            split: None,
            collapsed: false,
            catalogs: BTreeSet::new(),
            folded: BTreeSet::new(),
        }
    }
}
impl Saved {
    // A hand-edited or damaged file can never produce an unusable window.
    fn checked(mut self) -> Self {
        self.rail = if self.rail.is_finite() {
            self.rail.clamp(RAIL_MIN, RAIL_MAX)
        } else {
            RAIL_WIDTH
        };
        self.split = self.split.filter(|v| (0.0..=1.0).contains(v));
        self
    }
}

#[derive(Default)]
pub(super) struct Layout {
    pub(super) saved: Saved,
    // The project tree keeps its place while the active project changes.
    pub(super) tree: ScrollHandle,
    path: Option<PathBuf>,
}
impl Global for Layout {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Drag {
    Rail,
    Split,
}

fn read(path: &Path, limit: u64) -> Option<String> {
    use std::{fs::OpenOptions, io::Read, os::unix::fs::OpenOptionsExt};
    let mut raw = String::new();
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?
        .take(limit)
        .read_to_string(&mut raw)
        .ok()?;
    Some(raw)
}
fn load(dir: &Path) -> Saved {
    if let Some(saved) = read(&dir.join("layout.json"), 64 * 1024)
        .and_then(|raw| serde_json::from_str::<Saved>(&raw).ok())
    {
        return saved.checked();
    }
    // Earlier versions only kept the divider position.
    Saved {
        split: read(&dir.join("sidebar-split"), 64).and_then(|raw| raw.trim().parse().ok()),
        ..Saved::default()
    }
    .checked()
}
fn save(path: &Path, saved: &Saved) -> anyhow::Result<()> {
    let file = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    serde_json::to_writer(&file, saved)?;
    file.persist(path)?;
    Ok(())
}
pub(super) fn restore(cx: &mut App) {
    if let Ok(dir) = crate::history::private_dir("XDG_STATE_HOME", ".local/state") {
        cx.set_global(Layout {
            saved: load(&dir),
            tree: ScrollHandle::new(),
            path: Some(dir.join("layout.json")),
        });
    }
}
pub(super) fn width(cx: &App) -> f32 {
    cx.global::<Layout>().saved.rail
}
fn clamp(value: f32, height: f32) -> f32 {
    // Keep New chat, Search and one conversation above, and the filter and at
    // least two components below.
    value.clamp(148., (height - chrome::HEIGHT - 200.).max(148.))
}

impl Desk {
    pub(super) fn root(&self) -> Option<PathBuf> {
        self.project.profile.as_ref().map(|p| p.root.clone())
    }
    pub(super) fn folded(root: &Path, cx: &App) -> bool {
        cx.global::<Layout>().saved.folded.contains(root)
    }
    pub(super) fn fold(root: PathBuf, folded: bool, cx: &mut App) {
        let set = &mut cx.global_mut::<Layout>().saved.folded;
        if folded {
            set.insert(root);
        } else {
            set.remove(&root);
        }
        Self::keep_layout(cx);
    }
    pub(super) fn catalog_open(&self, cx: &App) -> bool {
        self.root()
            .is_none_or(|root| !cx.global::<Layout>().saved.catalogs.contains(&root))
    }
    pub(super) fn open_catalog(&self, open: bool, cx: &mut Context<Self>) {
        let Some(root) = self.root() else { return };
        let set = &mut cx.global_mut::<Layout>().saved.catalogs;
        let changed = if open {
            set.remove(&root)
        } else {
            set.insert(root)
        };
        if changed {
            Self::keep_layout(cx);
        }
        cx.notify();
    }
    pub(super) fn rail_open(&self, cx: &App) -> bool {
        !cx.global::<Layout>().saved.collapsed
    }
    pub(super) fn show_rail(&self, open: bool, cx: &mut Context<Self>) {
        let saved = &mut cx.global_mut::<Layout>().saved;
        if saved.collapsed == open {
            saved.collapsed = !open;
            Self::keep_layout(cx);
        }
        cx.notify();
    }

    fn keep_layout(cx: &mut App) {
        let layout = cx.global::<Layout>();
        let Some(path) = layout.path.clone() else {
            return;
        };
        let saved = layout.saved.clone();
        cx.background_executor()
            .spawn(async move {
                if let Err(error) = save(&path, &saved) {
                    eprintln!("Could not save the window layout: {error:#}");
                }
            })
            .detach();
    }

    pub(super) fn split_height(&self, rail: Div, height: f32, cx: &App) -> Div {
        match cx.global::<Layout>().saved.split {
            Some(ratio) => rail.h(px(clamp(height * ratio, height))).flex_shrink_0(),
            None => rail.max_h(px(clamp(height * 0.5, height))),
        }
    }

    fn finish_drag(&mut self, cx: &mut Context<Self>) {
        self.dragging = None;
        Self::keep_layout(cx);
        cx.notify();
    }

    fn handle(
        &self,
        drag: Drag,
        id: &'static str,
        name: &'static str,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let held = self.dragging == Some(drag);
        div()
            .id(id)
            .role(Role::Splitter)
            .aria_label(name)
            .flex()
            .flex_shrink_0()
            .group(id)
            .child(
                div()
                    .bg(rgb(if held { FOCUS } else { LINE }))
                    .group_hover(id, |s| s.bg(rgb(if held { FOCUS } else { 0x444444 })))
                    .map(|line| match drag {
                        Drag::Rail => line.w(px(1.)).h_full(),
                        Drag::Split => line.h(px(1.)).w_full(),
                    }),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    if event.click_count == 2 {
                        let saved = &mut cx.global_mut::<Layout>().saved;
                        match drag {
                            Drag::Rail => saved.rail = RAIL_WIDTH,
                            Drag::Split => saved.split = None,
                        }
                        this.finish_drag(cx);
                    } else {
                        this.dragging = Some(drag);
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.dragging.is_some() {
                        this.finish_drag(cx);
                    }
                }),
            )
    }

    /// Between the project tree and the component catalog.
    pub(super) fn splitter(&self, cx: &Context<Self>) -> impl IntoElement {
        self.handle(
            Drag::Split,
            "project-divider",
            "Resize projects and components",
            cx,
        )
        .items_center()
        .cursor(CursorStyle::ResizeUpDown)
        .h(px(9.))
        .w_full()
        .test_support()
    }

    /// Between the sidebar and the workspace. The grab area overlaps both.
    pub(super) fn rail_edge(&self, cx: &Context<Self>) -> impl IntoElement {
        self.handle(Drag::Rail, "rail-divider", "Resize the sidebar", cx)
            .justify_center()
            .cursor(CursorStyle::ResizeLeftRight)
            .absolute()
            .top_0()
            .bottom_0()
            .left(px(width(cx) - 4.))
            .w(px(7.))
            .test_support()
    }

    // Capture over the whole client while dragging. The pointer can cross the
    // filter, lists or editor without activating them or releasing the handle.
    pub(super) fn resize_layer(&self, drag: Drag, cx: &Context<Self>) -> impl IntoElement {
        div()
            .id("move-divider")
            .absolute()
            .inset_0()
            .occlude()
            .cursor(match drag {
                Drag::Rail => CursorStyle::ResizeLeftRight,
                Drag::Split => CursorStyle::ResizeUpDown,
            })
            .on_mouse_move(
                cx.listener(move |this, event: &MouseMoveEvent, window, cx| {
                    if !event.dragging() {
                        this.finish_drag(cx);
                        return;
                    }
                    let inset = gpui::component::window_paddings(window);
                    let content = chrome::content_size(window);
                    let saved = &mut cx.global_mut::<Layout>().saved;
                    match drag {
                        Drag::Rail => {
                            // The conversation always keeps a readable column.
                            let most = (f32::from(content.width) - 480.).clamp(RAIL_MIN, RAIL_MAX);
                            saved.rail =
                                f32::from(event.position.x - inset.left).clamp(RAIL_MIN, most);
                        }
                        Drag::Split => {
                            let height = f32::from(content.height);
                            let target =
                                f32::from(event.position.y - inset.top) - chrome::HEIGHT - 4.5;
                            saved.split = Some(clamp(target, height) / height.max(1.));
                        }
                    }
                    cx.notify();
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.finish_drag(cx);
                    cx.stop_propagation();
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.finish_drag(cx)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[::core::prelude::v1::test]
    fn layout_round_trip_limits_and_earlier_divider() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("layout.json");
        assert_eq!(load(dir.path()), Saved::default());
        // The position saved by an earlier version still applies.
        std::fs::write(dir.path().join("sidebar-split"), "0.52\n").unwrap();
        assert_eq!(load(dir.path()).split, Some(0.52));
        let saved = Saved {
            rail: 312.,
            split: Some(0.4),
            collapsed: true,
            folded: [PathBuf::from("/tmp/a")].into(),
            ..Saved::default()
        };
        save(&path, &saved).unwrap();
        assert_eq!(load(dir.path()), saved);
        for bad in [
            r#"{"rail":-3}"#,
            r#"{"rail":90000,"split":7}"#,
            r#"{"split":-1}"#,
            "invalid",
        ] {
            std::fs::write(&path, bad).unwrap();
            let v = load(dir.path());
            assert!((RAIL_MIN..=RAIL_MAX).contains(&v.rail), "{bad}");
            assert!(v.split.is_none_or(|s| (0.0..=1.0).contains(&s)), "{bad}");
        }
        for height in [540., 580., 770., 1024., 2000.] {
            assert!(clamp(0., height) >= 148.);
            assert!(height - clamp(height, height) >= 240.);
        }
    }
}
