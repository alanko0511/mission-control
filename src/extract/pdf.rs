//! PDF page rasterization with hayro (pure Rust), for OCR.

use std::sync::Arc;

use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::{LoadPdfError, Pdf};
use hayro::{PixmapSettings, RenderCache, RenderSettings};
use image::RgbImage;

/// Render scale: PDF points are 1/72 inch, so 2.0 gives 144 dpi, enough
/// for the OCR detector, which downsizes large pages anyway.
const SCALE: f32 = 2.0;
/// hayro sizes pixmaps with `u16`; keep pages comfortably inside that.
const MAX_SIDE_PX: f32 = 8000.0;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RenderError {
    #[error("the PDF is encrypted")]
    Encrypted,
    #[error("the PDF cannot be parsed")]
    Invalid,
}

/// Render every page of `bytes` in order and hand each image to `on_page`
/// (1-based page number). Pages are rendered one at a time so memory stays
/// bounded by a single page. Stops at the first error `on_page` returns.
pub fn for_each_page<E>(
    bytes: &[u8],
    mut on_page: impl FnMut(usize, RgbImage) -> Result<(), E>,
) -> Result<Result<(), E>, RenderError> {
    let pdf = Pdf::new(Arc::new(bytes.to_vec())).map_err(|e| match e {
        LoadPdfError::Decryption(_) => RenderError::Encrypted,
        LoadPdfError::Invalid => RenderError::Invalid,
    })?;
    let cache = RenderCache::new();
    let interpreter = InterpreterSettings::default();
    let render = RenderSettings::default();
    for (index, page) in pdf.pages().iter().enumerate() {
        let (width, height) = page.render_dimensions();
        let scale = SCALE.min(MAX_SIDE_PX / width.max(height).max(1.0));
        let pixmap = hayro::render(
            page,
            &cache,
            &interpreter,
            &render,
            &PixmapSettings {
                x_scale: scale,
                y_scale: scale,
                // The default background is transparent; OCR wants white paper.
                bg_color: hayro::vello_cpu::color::palette::css::WHITE,
            },
        );
        let rgb: Vec<u8> = pixmap
            .data_as_u8_slice()
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|[r, g, b, _alpha]| [*r, *g, *b])
            .collect();
        let image = RgbImage::from_raw(u32::from(pixmap.width()), u32::from(pixmap.height()), rgb)
            .ok_or(RenderError::Invalid)?;
        if let Err(e) = on_page(index + 1, image) {
            return Ok(Err(e));
        }
    }
    Ok(Ok(()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use test_support::pdf as test_pdf;

    #[test]
    fn renders_each_page_on_white() {
        let pdf = test_pdf::with_pages(&[test_pdf::Page::BlackBox, test_pdf::Page::Blank]);
        let mut pages = Vec::new();
        for_each_page(&pdf, |number, image| {
            pages.push((number, image));
            Ok::<_, ()>(())
        })
        .unwrap()
        .unwrap();

        assert_eq!(pages.len(), 2);
        let (number, first) = &pages[0];
        assert_eq!(*number, 1);
        // A 200x100 pt page at 2x.
        assert_eq!(first.dimensions(), (400, 200));
        // The box covers (20,20)-(70,70) pt from the bottom left.
        let inside = first.get_pixel(90, 200 - 90);
        let outside = first.get_pixel(390, 10);
        assert_eq!(inside.0, [0, 0, 0]);
        assert_eq!(outside.0, [255, 255, 255]);
        assert!(pages[1].1.pixels().all(|p| p.0 == [255, 255, 255]));
    }

    #[test]
    fn stops_at_the_first_callback_error() {
        let pdf = test_pdf::with_pages(&[test_pdf::Page::Blank, test_pdf::Page::Blank]);
        let mut seen = 0;
        let result = for_each_page(&pdf, |_, _| {
            seen += 1;
            Err("stop")
        });
        assert_eq!(result, Ok(Err("stop")));
        assert_eq!(seen, 1);
    }

    #[test]
    fn garbage_is_invalid() {
        assert_eq!(
            for_each_page(b"not a pdf", |_, _| Ok::<_, ()>(())),
            Err(RenderError::Invalid)
        );
    }
}
