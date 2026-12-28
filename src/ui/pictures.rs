//! Decode on demand. A thumbnail lives only as long as its element is in
//! the rendered tree. Opening the viewer requests a separate, larger raster.
use super::*;
use std::path::PathBuf;

#[derive(IntoElement)]
struct Thumbnail {
    desk: WeakEntity<Desk>,
    project: String,
    slug: String,
    reference: String,
    #[cfg(test)]
    fixture: Option<PathBuf>,
}

struct Raster {
    path: PathBuf,
    pixels: Arc<RenderImage>,
    original: Size<Pixels>,
}

impl Raster {
    fn load(path: PathBuf, max: u32) -> Option<Self> {
        let mut image = crate::uploads::decode_image(&path).ok()??;
        let original = size(px(image.width() as f32), px(image.height() as f32));
        if image.width().max(image.height()) > max {
            image = image.thumbnail(max, max);
        }
        let mut pixels = image.into_rgba8();
        for p in pixels.pixels_mut() {
            p.0.swap(0, 2);
        }
        Some(Self {
            path,
            pixels: Arc::new(RenderImage::new([image::Frame::new(pixels)])),
            original,
        })
    }

    fn release(self, cx: &mut App) {
        cx.drop_image(self.pixels, None);
    }
}

// Limit concurrent large decodes when a whole album is dropped together.
static DECODERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

#[derive(Default)]
struct Preview {
    ready: bool,
    image: Option<Raster>,
}

impl RenderOnce for Thumbnail {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            desk,
            project,
            slug,
            reference,
            #[cfg(test)]
            fixture,
        } = self;
        let name = reference.rsplit('/').next().unwrap_or_default().to_owned();
        let id = SharedString::from(format!("preview-{project}-{slug}-{reference}"));
        let state = window.use_keyed_state(id, cx, move |_, cx: &mut Context<Preview>| {
            cx.on_release(|state, cx| {
                if let Some(image) = state.image.take() {
                    image.release(cx);
                }
            })
            .detach();
            cx.spawn(async move |view, cx| {
                let Ok(_permit) = DECODERS.acquire().await else {
                    return;
                };
                if view.upgrade().is_none() {
                    return;
                }
                let loaded = cx
                    .background_spawn(async move {
                        let path = || crate::uploads::preview_path(&project, &slug, &reference);
                        #[cfg(test)]
                        let path = || {
                            fixture.as_deref().map_or_else(path, |root| {
                                crate::uploads::preview_path_in(root, &project, &slug, &reference)
                            })
                        };
                        Raster::load(path().ok()?, 192)
                    })
                    .await;
                let _ = view.update(cx, |state, cx| {
                    state.ready = true;
                    state.image = loaded;
                    cx.notify();
                });
            })
            .detach();
            Preview::default()
        });
        let preview = state.read(cx);
        let frame = row()
            .w(px(80.))
            .h(px(56.))
            .flex_shrink_0()
            .justify_center()
            .rounded(px(RADIUS))
            .overflow_hidden()
            .bg(rgb(WELL))
            .border_1()
            .border_color(rgb(EDGE));
        if let Some(image) = &preview.image {
            let path = image.path.clone();
            frame
                .id("picture-thumb")
                .role(Role::Button)
                .aria_label(format!("Open {name}"))
                .test_support()
                .cursor_pointer()
                .hover(|el| el.border_color(rgb(FOCUS)))
                .tooltip(move |window, cx| Tooltip::new(format!("Open {name}")).build(window, cx))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    let _ = desk.update(cx, |desk, cx| desk.open_picture(path.clone(), cx));
                })
                .child(
                    img(image.pixels.clone())
                        .size_full()
                        .object_fit(ObjectFit::Contain),
                )
                .into_any_element()
        } else {
            frame
                .child(caption(if preview.ready {
                    "No preview"
                } else {
                    "Loading…"
                }))
                .into_any_element()
        }
    }
}

impl Desk {
    pub(super) fn upload_previews(&self, text: &str, cx: &Context<Self>) -> Option<AnyElement> {
        let mut shown = HashSet::new();
        let mut images = crate::uploads::labels(text)
            .filter_map(|(range, name)| {
                let reference = &text[range];
                (crate::uploads::is_image_name(name) && shown.insert(reference))
                    .then_some(reference)
            })
            .peekable();
        images.peek()?;
        let project = self.project.id();
        let slug = &self.project.items[self.index].slug;
        Some(
            row()
                .id("picture-strip")
                .h(px(58.))
                .w_full()
                .min_w_0()
                .flex_shrink_0()
                .overflow_x_scroll()
                .children(images.enumerate().map(|(i, reference)| {
                    div().id(("picture", i)).flex_shrink_0().child(Thumbnail {
                        project: project.clone(),
                        slug: slug.clone(),
                        reference: reference.to_owned(),
                        desk: cx.weak_entity(),
                        #[cfg(test)]
                        fixture: self.fixture_uploads(),
                    })
                }))
                .into_any_element(),
        )
    }

    pub(super) fn close_picture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.picture = None;
        if let Some(field) = self.goal_attachment_field() {
            field.update(cx, |field, cx| field.focus(window, cx));
        } else {
            self.restore_focus(window, cx);
        }
        cx.notify();
    }

    pub(super) fn open_picture(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let owner = cx.weak_entity();
        self.picture = Some(cx.new(|cx| Viewer::new(owner, path, cx)));
        cx.notify();
    }
}

const HEADER: f32 = 52.;
const STEP: f32 = 1.25;

#[derive(Default)]
struct Zoom {
    scale: Option<f32>,
    offset: Point<Pixels>,
}

impl Zoom {
    fn fit(area: Size<Pixels>, image: Size<Pixels>) -> f32 {
        ((area.width - px(32.)) / image.width)
            .min((area.height - px(32.)) / image.height)
            .min(1.)
    }
    fn scale(&self, area: Size<Pixels>, image: Size<Pixels>) -> f32 {
        self.scale.unwrap_or_else(|| Self::fit(area, image))
    }
    fn clamp(&mut self, area: Size<Pixels>, image: Size<Pixels>) {
        let scale = self.scale(area, image);
        let x = ((image.width * scale - area.width) / 2.).max(px(0.));
        let y = ((image.height * scale - area.height) / 2.).max(px(0.));
        self.offset.x = self.offset.x.clamp(-x, x);
        self.offset.y = self.offset.y.clamp(-y, y);
    }
    fn change(
        &mut self,
        area: Size<Pixels>,
        image: Size<Pixels>,
        factor: f32,
        anchor: Point<Pixels>,
    ) {
        let old = self.scale(area, image);
        let next = (old * factor).clamp(Self::fit(area, image).min(0.1), 32.);
        self.offset = anchor + (self.offset - anchor) * (next / old);
        self.scale = Some(next);
        self.clamp(area, image);
    }
}

pub(super) struct Viewer {
    owner: WeakEntity<Desk>,
    name: String,
    preview: Preview,
    zoom: Zoom,
    drag: Option<Point<Pixels>>,
}

impl Viewer {
    fn new(owner: WeakEntity<Desk>, path: PathBuf, cx: &mut Context<Self>) -> Self {
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        cx.on_release(|viewer, cx| {
            if let Some(image) = viewer.preview.image.take() {
                image.release(cx);
            }
        })
        .detach();
        cx.spawn(async move |view, cx| {
            let Ok(_permit) = DECODERS.acquire().await else {
                return;
            };
            if view.upgrade().is_none() {
                return;
            }
            let image = cx
                .background_spawn(async move { Raster::load(path, 4096) })
                .await;
            let _ = view.update(cx, |viewer, cx| {
                viewer.preview = Preview { image, ready: true };
                cx.notify();
            });
        })
        .detach();
        Self {
            owner,
            name,
            preview: Default::default(),
            zoom: Default::default(),
            drag: None,
        }
    }

    fn area(window: &Window) -> Size<Pixels> {
        let viewport = chrome::content_size(window);
        size(
            viewport.width,
            viewport.height - px(chrome::HEIGHT + HEADER),
        )
    }

    fn adjust(
        &mut self,
        factor: f32,
        at: Option<Point<Pixels>>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(image) = &self.preview.image {
            let area = Self::area(window);
            let center = window.viewport_size();
            let anchor = at
                .map(|p| {
                    p - point(
                        center.width / 2.,
                        (center.height + px(chrome::HEIGHT + HEADER)) / 2.,
                    )
                })
                .unwrap_or_default();
            self.zoom.change(area, image.original, factor, anchor);
            cx.notify();
        }
    }

    #[cfg(all(test, feature = "ui-tests"))]
    pub(super) fn filename(&self) -> &str {
        &self.name
    }

    #[cfg(all(test, feature = "ui-tests"))]
    pub(super) fn position(&self) -> (Option<f32>, Point<Pixels>) {
        (self.zoom.scale, self.zoom.offset)
    }

    pub(super) fn key(&mut self, key: &str, window: &Window, cx: &mut Context<Self>) {
        match key {
            "+" | "=" | "plus" => self.adjust(STEP, None, window, cx),
            "-" | "minus" => self.adjust(1. / STEP, None, window, cx),
            "0" | "1" => {
                self.zoom = Zoom {
                    scale: (key == "1").then_some(1.),
                    ..Default::default()
                };
                cx.notify();
            }
            _ => {}
        }
    }
}

impl Render for Viewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let area = Self::area(window);
        let mut toolbar = row()
            .h(px(HEADER))
            .flex_shrink_0()
            .px_4()
            .border_b_1()
            .border_color(rgb(LINE))
            .child(title(self.name.clone()).min_w_0().truncate());
        let mut canvas = div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .bg(rgb(WELL));
        if let Some(image) = &self.preview.image {
            let original = image.original;
            self.zoom.clamp(area, original);
            let scale = self.zoom.scale(area, original);
            let width = original.width * scale;
            let height = original.height * scale;
            toolbar = toolbar.child(figures(
                format!(
                    "{} × {}",
                    f32::from(original.width),
                    f32::from(original.height)
                ),
                MUTED,
            ));
            canvas = canvas
                .cursor(if self.drag.is_some() {
                    CursorStyle::ClosedHand
                } else {
                    CursorStyle::OpenHand
                })
                .on_scroll(cx.listener(|viewer, event: &ScrollEvent, window, cx| {
                    let delta = f32::from(event.delta.pixel_delta(px(40.)).y);
                    viewer.adjust(
                        (delta / 200.).clamp(-1., 1.).exp(),
                        Some(event.position),
                        window,
                        cx,
                    );
                    cx.stop_propagation();
                }))
                .on_pinch(cx.listener(|viewer, event: &PinchEvent, window, cx| {
                    viewer.adjust(1. + event.delta, Some(event.position), window, cx);
                    cx.stop_propagation();
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|viewer, event: &MouseDownEvent, window, cx| {
                        if event.click_count == 2 {
                            viewer.key(
                                if viewer.zoom.scale.is_some() {
                                    "0"
                                } else {
                                    "1"
                                },
                                window,
                                cx,
                            );
                        } else {
                            viewer.drag = Some(event.position);
                            cx.notify();
                        }
                    }),
                )
                .on_mouse_move(cx.listener(|viewer, event: &MouseMoveEvent, _, cx| {
                    if let Some(previous) = viewer.drag {
                        if event.pressed_button == Some(MouseButton::Left) {
                            viewer.zoom.offset += event.position - previous;
                            viewer.drag = Some(event.position);
                        } else {
                            viewer.drag = None;
                        }
                        cx.notify();
                    }
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|viewer, _, _, cx| {
                        viewer.drag = None;
                        cx.notify();
                    }),
                )
                .on_mouse_up_out(
                    MouseButton::Left,
                    cx.listener(|viewer, _, _, cx| {
                        if viewer.drag.take().is_some() {
                            cx.notify();
                        }
                    }),
                )
                .child(
                    img(image.pixels.clone())
                        .absolute()
                        .left((area.width - width) / 2. + self.zoom.offset.x)
                        .top((area.height - height) / 2. + self.zoom.offset.y)
                        .w(width)
                        .h(height),
                );
        } else {
            canvas = canvas.flex().items_center().justify_center().child(caption(
                if self.preview.ready {
                    "This image could not be opened."
                } else {
                    "Opening image…"
                },
            ));
        }
        let percent = self
            .preview
            .image
            .as_ref()
            .map(|image| format!("{:.0}%", self.zoom.scale(area, image.original) * 100.));
        let owner = self.owner.clone();
        let control = |id: &'static str, label: String, hint: &'static str, key: &'static str| {
            action(id, label)
                .ghost()
                .tooltip(hint)
                .on_click(cx.listener(move |viewer, _, window, cx| viewer.key(key, window, cx)))
        };
        toolbar = toolbar
            .child(div().flex_1())
            .child(control("picture-fit", "Fit".into(), "Fit image  0", "0"))
            .child(control("picture-out", "−".into(), "Zoom out  −", "-"))
            .child(
                control(
                    "picture-actual",
                    percent.unwrap_or_else(|| "…".into()),
                    "Actual size  1",
                    "1",
                )
                .w(px(66.)),
            )
            .child(control("picture-in", "+".into(), "Zoom in  +", "+"))
            .child(
                tool("picture-close", IconName::X, "Close image  Esc").on_click(
                    move |_, window, cx| {
                        let _ = owner.update(cx, |desk, cx| desk.close_picture(window, cx));
                    },
                ),
            );
        column()
            .id("picture-viewer")
            .test_support()
            .absolute()
            .inset_0()
            .top(px(chrome::HEIGHT))
            .occlude()
            .bg(rgb(BASE))
            .child(toolbar)
            .child(canvas.id("picture-canvas").test_support())
    }
}

#[cfg(test)]
mod tests {
    use super::{Point, Zoom, point, px, size};
    #[test]
    fn fit_preserves_small_images_and_pan_keeps_the_viewport_on_the_image() {
        let area = size(px(800.), px(600.));
        let image = size(px(1600.), px(1200.));
        let mut zoom = Zoom::default();
        assert_eq!(zoom.scale(area, size(px(100.), px(50.))), 1.);
        assert!(zoom.scale(area, image) < 0.5);
        let focus = point(px(150.), px(-90.));
        zoom.change(area, image, 2., focus);
        assert_eq!(zoom.offset, -focus);
        zoom.offset = point(px(9000.), px(-9000.));
        zoom.clamp(area, image);
        assert!(zoom.offset.x < px(400.) && zoom.offset.y > px(-300.));
        zoom.change(area, image, 0.5, focus);
        assert_eq!(zoom.offset, Point::default());
    }
}
