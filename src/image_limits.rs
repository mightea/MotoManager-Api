//! Bounded image decoding and resizing for untrusted uploads.
//!
//! `image::load_from_memory` uses the crate's default limits (512 MiB per
//! decode, no width/height cap), and `DynamicImage::resize` happily *enlarges*
//! while keeping the aspect ratio: a tiny 1×8000 PNG asked for `width=2048`
//! became a 2048×16 384 000 buffer. Every decode of user-supplied image bytes
//! goes through here instead.

use image::{DynamicImage, ImageFormat, ImageReader, Limits};

/// Largest accepted side of a decoded image, in pixels.
pub const MAX_DECODE_SIDE: u32 = 12_000;
/// Largest allocation a single decode may make.
pub const MAX_DECODE_ALLOC: u64 = 256 * 1024 * 1024;

fn limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DECODE_SIDE);
    limits.max_image_height = Some(MAX_DECODE_SIDE);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    limits
}

/// A decoder for `data` (format sniffed from the bytes) with the limits set.
pub fn reader(data: &[u8]) -> image::ImageResult<ImageReader<std::io::Cursor<&[u8]>>> {
    let mut reader = ImageReader::new(std::io::Cursor::new(data)).with_guessed_format()?;
    reader.limits(limits());
    Ok(reader)
}

/// Decode untrusted image bytes with dimension and allocation limits.
pub fn decode(data: &[u8]) -> image::ImageResult<DynamicImage> {
    reader(data)?.decode()
}

/// The size a `(width, height)` request resolves to for a `src_w`×`src_h`
/// image: fits inside the requested box (a 0 side is unconstrained, capped at
/// `max_side`), keeps the aspect ratio, and never enlarges.
pub fn fit_within(src_w: u32, src_h: u32, width: u32, height: u32, max_side: u32) -> (u32, u32) {
    let box_w = if width > 0 { width } else { max_side }
        .min(max_side)
        .min(src_w);
    let box_h = if height > 0 { height } else { max_side }
        .min(max_side)
        .min(src_h);
    if src_w == 0 || src_h == 0 {
        return (0, 0);
    }
    let ratio = f64::min(box_w as f64 / src_w as f64, box_h as f64 / src_h as f64);
    (
        ((src_w as f64 * ratio).round() as u32).max(1),
        ((src_h as f64 * ratio).round() as u32).max(1),
    )
}

/// Scale `src_w`×`src_h` to `target_w` wide, keeping the aspect ratio, but
/// never taller than `max_h` (the width shrinks instead).
pub fn scale_to_width(src_w: u32, src_h: u32, target_w: u32, max_h: u32) -> (u32, u32) {
    let src_w = src_w.max(1) as u64;
    let src_h = src_h.max(1) as u64;
    let h = src_h * target_w as u64 / src_w;
    if h <= max_h as u64 {
        (target_w, (h as u32).max(1))
    } else {
        (((src_w * max_h as u64 / src_h) as u32).max(1), max_h)
    }
}

/// Decode, shrink to fit the requested box (never enlarging), and re-encode.
pub fn resize_bounded(
    data: &[u8],
    width: u32,
    height: u32,
    max_side: u32,
    format: ImageFormat,
) -> Result<Vec<u8>, String> {
    let img = decode(data).map_err(|e| format!("Failed to load image: {e}"))?;
    let (w, h) = fit_within(img.width(), img.height(), width, height, max_side);
    let resized = if (w, h) == (img.width(), img.height()) {
        img
    } else {
        img.resize_exact(w, h, image::imageops::FilterType::Lanczos3)
    };
    let mut buf = std::io::Cursor::new(Vec::new());
    resized
        .write_to(&mut buf, format)
        .map_err(|e| format!("Failed to encode image: {e}"))?;
    Ok(buf.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_enlarges_a_thin_image() {
        // The old code turned this into 2048×16 384 000.
        assert_eq!(fit_within(1, 8000, 2048, 0, 2048), (1, 2048));
        assert_eq!(fit_within(8000, 1, 0, 2048, 2048), (2048, 1));
        assert_eq!(fit_within(100, 50, 400, 0, 2048), (100, 50));
    }

    #[test]
    fn shrinks_into_the_box_keeping_aspect() {
        assert_eq!(fit_within(4000, 3000, 400, 0, 2048), (400, 300));
        assert_eq!(fit_within(4000, 3000, 0, 300, 2048), (400, 300));
        assert_eq!(fit_within(4000, 3000, 400, 400, 2048), (400, 300));
    }

    #[test]
    fn ocr_scaling_caps_the_height() {
        assert_eq!(scale_to_width(1240, 1754, 2480, 14_000), (2480, 3508));
        assert_eq!(scale_to_width(1, 60_000, 2480, 14_000), (1, 14_000));
    }

    #[test]
    fn oversized_declared_dimensions_are_refused() {
        // A 1×60000 PNG header: decoding must fail on the limit, not allocate.
        let img = image::GrayImage::new(1, 13_000);
        let mut png = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png, ImageFormat::Png).unwrap();
        assert!(decode(png.get_ref()).is_err());
    }
}
