//! User uploads retain their exact bytes in the conversation's read-only mount.
//! Inline images supplement those files only for image-capable message transports.
use super::*;

fn preview(path: &Path) -> Result<Option<String>> {
    let Some(mut raster) = crate::uploads::decode_image(path)? else {
        return Ok(None);
    };
    // Fit each inline copy into the same PNG envelope as a Mark capture.
    // Always retain the full original, including animation and metadata.
    let mut edge = 2048;
    loop {
        if raster.width().max(raster.height()) > edge {
            raster = raster.thumbnail(edge, edge);
        }
        let mut bytes = Vec::new();
        raster.write_with_encoder(image::codecs::png::PngEncoder::new(&mut bytes))?;
        if bytes.len() <= 5_000_000 {
            return Ok(Some(STANDARD.encode(bytes)));
        }
        ensure!(edge > 256, "Cannot generate a preview");
        edge /= 2;
    }
}

pub(super) async fn previews(paths: &[PathBuf], vision: bool, emit: Sink<'_>) -> Vec<String> {
    if !vision || paths.is_empty() {
        return vec![];
    }
    let sources = paths.to_vec();
    let result = tokio::task::spawn_blocking(move || {
        let mut inline = Vec::new();
        let mut skipped = false;
        // Keep a single transport message bounded even for a directory's
        // worth of pictures. Originals remain readable through their paths.
        let mut remaining = 14 * 1024 * 1024;
        for path in sources {
            match preview(&path) {
                Ok(Some(data)) if data.len() <= remaining => {
                    remaining -= data.len();
                    inline.push(data);
                }
                Ok(None) => {}
                _ => skipped = true,
            }
        }
        (inline, skipped)
    })
    .await;
    let (inline, skipped) = result.unwrap_or_else(|_| (Vec::new(), true));
    if skipped {
        emit(Signal::Status(
            "Some images are available as local files only".into(),
        ));
    }
    inline
}
