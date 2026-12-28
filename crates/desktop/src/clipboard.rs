//! Image clipboard conversion shared by the native desktop and EmuPilot Tools.

use super::*;
use image::{ExtendedColorType, ImageEncoder, ImageFormat, ImageReader, Limits, codecs::png::PngEncoder};
use std::io::Cursor;

const MAX_EDGE: u32 = 16_384;
const MAX_PIXELS: usize = 16 * 1024 * 1024;

pub(super) enum Content {
    Text(String),
    Image(ColorImage),
}

impl Content {
    pub(super) fn copy(self, ctx: &Context) {
        match self {
            Self::Text(text) => ctx.copy_text(text),
            Self::Image(image) => ctx.copy_image(image),
        }
    }
}

pub(super) fn decode(kind: ClipboardKind, payload: Vec<u8>) -> Option<Content> {
    match kind {
        ClipboardKind::Text => Some(Content::Text(String::from_utf8_lossy(&payload).into_owned())),
        ClipboardKind::Image => decode_png(&payload).map(Content::Image),
        ClipboardKind::Files => None,
    }
}

/// Returns a PNG only when the system clipboard currently holds an image.
pub(super) fn host_image() -> Option<Vec<u8>> {
    let image = arboard::Clipboard::new().ok()?.get_image().ok()?;
    encode_rgba(image.width, image.height, &image.bytes)
}

fn decode_png(png: &[u8]) -> Option<ColorImage> {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_EDGE);
    limits.max_image_height = Some(MAX_EDGE);
    limits.max_alloc = Some((MAX_PIXELS * 8) as u64);
    let mut reader = ImageReader::with_format(Cursor::new(png), ImageFormat::Png);
    reader.limits(limits);
    let image = reader.decode().ok()?.into_rgba8();
    let size = [usize::try_from(image.width()).ok()?, usize::try_from(image.height()).ok()?];
    (size[0].checked_mul(size[1])? <= MAX_PIXELS).then(|| ColorImage::from_rgba_unmultiplied(size, image.as_raw()))
}

fn encode_rgba(width: usize, height: usize, rgba: &[u8]) -> Option<Vec<u8>> {
    let pixels = width.checked_mul(height)?;
    if pixels == 0 || pixels > MAX_PIXELS || pixels.checked_mul(4)? != rgba.len() {
        return None;
    }
    let (width, height) = (u32::try_from(width).ok()?, u32::try_from(height).ok()?);
    if width > MAX_EDGE || height > MAX_EDGE {
        return None;
    }
    let mut png = Vec::new();
    PngEncoder::new(&mut png).write_image(rgba, width, height, ExtendedColorType::Rgba8).ok()?;
    (png.len() <= emupilot_tools_proto::MAX_PAYLOAD as usize).then_some(png)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_round_trip_preserves_clipboard_pixels() {
        let pixels = [0xff, 0x20, 0x80, 0xe0, 0x10, 0x30, 0x50, 0x70];
        let png = encode_rgba(2, 1, &pixels).unwrap();
        let Some(Content::Image(image)) = decode(ClipboardKind::Image, png) else { panic!("not an image") };
        assert_eq!(image.size, [2, 1]);
        assert_eq!(image.pixels[0], Color32::from_rgba_unmultiplied(0xff, 0x20, 0x80, 0xe0));
        assert_eq!(image.pixels[1], Color32::from_rgba_unmultiplied(0x10, 0x30, 0x50, 0x70));
    }

    #[test]
    fn invalid_or_unsupported_clipboards_are_rejected() {
        assert!(decode(ClipboardKind::Image, b"not png".to_vec()).is_none());
        assert!(decode(ClipboardKind::Files, b"[]".to_vec()).is_none());
        assert!(encode_rgba(2, 2, &[0; 4]).is_none());
    }
}
