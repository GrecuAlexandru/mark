//! Design tokens and the primitives every view is built from. Views choose a
//! token by its role. No other module should introduce a color or a radius.
use super::*;
use std::borrow::Cow;

// Surfaces, from the back of the window to the front.
pub(super) const RAIL: u32 = 0x141414;
pub(super) const BASE: u32 = 0x171717;
pub(super) const WELL: u32 = 0x111111;
pub(super) const RAISED: u32 = 0x202020;
pub(super) const HOVER: u32 = 0x252525;
pub(super) const SELECTED: u32 = 0x2c2c2c;
// Separators between regions, and the edge of a floating or editable surface.
pub(super) const LINE: u32 = 0x262626;
pub(super) const EDGE: u32 = 0x353535;
// Text. MUTED keeps at least 4.5:1 against RAISED.
pub(super) const INK: u32 = 0xe8e8e8;
pub(super) const BODY: u32 = 0xa8a8a8;
pub(super) const MUTED: u32 = 0x8a8a8a;
pub(super) const FAINT: u32 = 0x5c5c5c;
pub(super) const FOCUS: u32 = 0x9c9c9c;
// Color always means something: a failure, a decision, or a changed line.
pub(super) const WARN: u32 = 0xf09a92;
pub(super) const AMBER: u32 = 0xdcb474;
pub(super) const ADDED: u32 = 0x8fc7a0;
pub(super) const REMOVED: u32 = 0xe3a19c;
pub(super) const ADDED_BG: u32 = 0x18241c;
pub(super) const REMOVED_BG: u32 = 0x2a1b1b;

// Type scale.
pub(super) const META: f32 = 12.;
pub(super) const UI: f32 = 13.;
pub(super) const READ: f32 = 14.;
pub(super) const HEAD: f32 = 16.;
pub(super) const CODE: f32 = 12.5;

// Geometry.
pub(super) const ROW: f32 = 28.;
pub(super) const RADIUS: f32 = 6.;
pub(super) const RADIUS_L: f32 = 12.;
pub(super) const COLUMN: f32 = 768.;
pub(super) const GUTTER: f32 = 32.;

pub(super) const SANS: &str = "Inter";
pub(super) const MONO: &str = "Geist Mono";

pub(super) fn configure(cx: &mut App) {
    cx.set_global(insights::Accounts::default());
    cx.set_global(layout::Layout::default());
    let fonts: [&'static [u8]; 5] = [
        include_bytes!("../../assets/fonts/Inter-Regular.ttf"),
        include_bytes!("../../assets/fonts/Inter-Medium.ttf"),
        include_bytes!("../../assets/fonts/Inter-SemiBold.ttf"),
        include_bytes!("../../assets/fonts/Inter-Italic.ttf"),
        include_bytes!("../../assets/fonts/GeistMono-Regular.ttf"),
    ];
    // Text still renders in the system font if a face cannot be registered.
    if let Err(error) = cx
        .text_system()
        .add_fonts(fonts.into_iter().map(Cow::Borrowed).collect())
    {
        eprintln!("Interface fonts unavailable: {error:#}");
    }
    Theme::change(ThemeMode::Dark, None, cx);
    Theme::update(cx, |theme| {
        theme.font_family = SANS.into();
        theme.mono_font_family = MONO.into();
        theme.mono_font_size = px(CODE);
        // The library sizes menus and fields at 0.875 of this, which makes
        // them match the controls.
        theme.font_size = px(UI / 0.875);
        theme.radius = px(RADIUS);
        theme.radius_lg = px(RADIUS_L);
        theme.window_radius = px(0.);
        theme.focus_ring = false;
        let c = &mut theme.colors;
        let tone = |v: u32| Hsla::from(rgb(v));
        c.background = tone(BASE);
        c.foreground = tone(INK);
        c.muted = tone(RAISED);
        c.muted_foreground = tone(MUTED);
        c.border = tone(EDGE);
        c.input = tone(EDGE);
        c.window_border = tone(EDGE);
        c.ring = tone(FOCUS);
        c.caret = tone(INK);
        c.selection = rgba(0xffffff2e).into();
        c.accent = tone(HOVER);
        c.accent_foreground = tone(INK);
        c.popover = tone(RAISED);
        c.popover_foreground = tone(INK);
        c.primary = tone(INK);
        c.primary_foreground = tone(BASE);
        c.button_primary = tone(INK);
        c.button_primary_foreground = tone(BASE);
        c.button_primary_hover = tone(0xffffff);
        c.button_primary_active = tone(0xcfcfcf);
        c.secondary = tone(RAISED);
        c.secondary_hover = tone(HOVER);
        c.secondary_active = tone(SELECTED);
        c.secondary_foreground = tone(INK);
        c.button = tone(0x262626);
        c.button_hover = tone(SELECTED);
        c.button_active = tone(0x333333);
        c.button_foreground = tone(INK);
        c.link = tone(INK);
        c.link_hover = tone(0xffffff);
        c.danger = tone(WARN);
        c.warning = tone(AMBER);
        c.success = tone(ADDED);
        c.scrollbar = rgba(0).into();
        c.scrollbar_thumb = rgba(0xffffff26).into();
        c.scrollbar_thumb_hover = rgba(0xffffff47).into();
    });
}

pub(super) fn row() -> Div {
    div().flex().flex_row().items_center().gap_2()
}
pub(super) fn column() -> Div {
    div().flex().flex_col()
}
pub(super) fn text(s: impl Into<SharedString>, size: f32, color: u32) -> Div {
    div()
        .text_size(px(size))
        .text_color(rgb(color))
        .child(s.into())
}
pub(super) fn caption(s: impl Into<SharedString>) -> Div {
    text(s, META, MUTED)
}
pub(super) fn title(s: impl Into<SharedString>) -> Div {
    text(s, READ, INK).font_weight(FontWeight::MEDIUM)
}
pub(super) fn heading(s: impl Into<SharedString>) -> Div {
    text(s, HEAD, INK)
        .font_weight(FontWeight::SEMIBOLD)
        .line_height(px(24.))
}
/// Digits keep one width, so a changing number never moves its neighbors.
pub(super) fn figures(s: impl Into<SharedString>, color: u32) -> Div {
    caption(s)
        .text_color(rgb(color))
        .font_features(FontFeatures(Arc::new(vec![("tnum".into(), 1)])))
        .flex_shrink_0()
}
pub(super) fn icon(name: IconName, size: f32, color: u32) -> Svg {
    svg()
        .path(name.path())
        .size(px(size))
        .flex_shrink_0()
        .text_color(rgb(color))
}
pub(super) fn dot(color: u32) -> Div {
    div()
        .size(px(6.))
        .flex_shrink_0()
        .rounded_full()
        .bg(rgb(color))
}
/// A quiet icon button. Its name is both the tooltip and the accessible label.
pub(super) fn tool(
    id: impl Into<ElementId>,
    glyph: IconName,
    hint: impl Into<SharedString>,
) -> Button {
    let hint = hint.into();
    // The shortcut belongs in the tooltip, not in the control's name.
    let name = hint.split("  ").next().unwrap_or_default().to_owned();
    Button::new(id)
        .ghost()
        .small()
        .compact()
        .icon(glyph)
        .text_color(rgb(MUTED))
        .cursor_pointer()
        .tooltip(hint)
        .accessibility_label(name)
}
/// A text button at the size used across every bar and panel.
pub(super) fn action(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    Button::new(id)
        .small()
        .h(px(26.))
        .px(px(9.))
        .rounded(px(RADIUS))
        .text_size(px(UI))
        .cursor_pointer()
        .label(label)
}
/// A selectable row shared by the sidebar, menus and result lists.
pub(super) fn item(
    id: impl Into<ElementId>,
    name: impl Into<SharedString>,
    selected: bool,
) -> Stateful<Div> {
    row()
        .id(id)
        .role(Role::Button)
        .aria_label(name.into())
        .aria_selected(selected)
        .h(px(ROW))
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .px_2()
        .gap_2()
        .rounded(px(RADIUS))
        .text_size(px(UI))
        .text_color(rgb(if selected { INK } else { BODY }))
        .cursor_pointer()
        .when(selected, |r| r.bg(rgb(SELECTED)))
        .when(!selected, |r| {
            r.hover(|r| r.bg(rgb(HOVER)).text_color(rgb(INK)))
        })
}
/// The one floating surface: menus, popovers and dialogs.
pub(super) fn surface() -> Div {
    column()
        .bg(rgb(RAISED))
        .border_1()
        .border_color(rgb(EDGE))
        .rounded(px(10.))
        .shadow_lg()
        .occlude()
        .text_size(px(UI))
        .text_color(rgb(INK))
}
/// Fade in once, when the element first appears. Its place never changes.
pub(super) fn appear(
    id: impl Into<ElementId>,
    child: impl IntoElement + 'static,
) -> impl IntoElement {
    div().child(child).with_animation(
        id,
        Animation::new(Duration::from_millis(110)).with_easing(gpui::ease_out_quint()),
        |el, at| el.opacity(at),
    )
}
/// Shown on hover of `group` or keyboard focus, always taking its space.
pub(super) fn revealed(group: impl Into<SharedString>, child: impl IntoElement) -> Div {
    div()
        .flex_shrink_0()
        .opacity(0.)
        .group_hover(group, |s| s.opacity(1.))
        .in_focus(|s| s.opacity(1.))
        .child(child)
}
pub(super) fn separator() -> Div {
    div().h(px(1.)).w_full().flex_shrink_0().bg(rgb(LINE))
}
