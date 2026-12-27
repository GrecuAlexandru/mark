//! One vector source for the window, the in-app logo and StatusNotifierItem.
use gpui::{IntoElement, RenderImage, Styled, Window, img, px};
use image::{Frame, RgbaImage};
use resvg::{tiny_skia, usvg};
use std::{cell::RefCell, collections::HashMap, sync::Arc};

pub(super) const ID: &str = "mark";

pub(super) fn raster(size: u32) -> RgbaImage {
    let svg = usvg::Tree::from_data(include_bytes!("../../assets/mark.svg"), &Default::default())
        .expect("valid embedded Mark logo");
    // Average 4×4 samples in premultiplied space to preserve the thin cyan eyes
    // and avoid dark edges against the panel, including at fractional scales.
    let side = size * 4;
    let mut pixmap = tiny_skia::Pixmap::new(side, side).unwrap();
    let scale = side as f32 / svg.size().width();
    resvg::render(
        &svg,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    let samples = RgbaImage::from_raw(side, side, pixmap.take()).unwrap();
    let mut rgba = image::imageops::thumbnail(&samples, size, size);
    for pixel in rgba.pixels_mut() {
        let [r, g, b, a] = pixel.0;
        let color = tiny_skia::PremultipliedColorU8::from_rgba(r, g, b, a)
            .unwrap()
            .demultiply();
        pixel.0 = [color.red(), color.green(), color.blue(), color.alpha()];
    }
    rgba
}

pub(super) fn logo(diameter: f32, window: &Window) -> impl IntoElement {
    thread_local! {
        static CACHE: RefCell<HashMap<u32, Arc<RenderImage>>> = RefCell::default();
    }
    let pixels = (diameter * window.scale_factor()).round() as u32;
    let image = CACHE.with_borrow_mut(|cache| {
        cache
            .entry(pixels)
            .or_insert_with(|| {
                let mut bgra = raster(pixels);
                for pixel in bgra.pixels_mut() {
                    pixel.0.swap(0, 2);
                }
                Arc::new(RenderImage::new([Frame::new(bgra)]))
            })
            .clone()
    });
    img(image).size(px(diameter)).flex_shrink_0()
}
