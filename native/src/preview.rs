//! Pictures in the chat (PROTOCOL.md: Files, `thumb`): the small JPEG a sharer sends along with an
//! image, and the frames of a GIF to play once it's downloaded.

use std::path::Path;
use std::time::Duration;

use base64::Engine;
use image::{AnimationDecoder, DynamicImage, ImageReader, RgbaImage};
use slint::{Rgba8Pixel, SharedPixelBuffer};

/// The thumbnail's longest side, and its most bytes (base64 makes it a third bigger: it has to
/// fit in one chat message with room to spare).
const THUMB_SIDE: u32 = 320;
const THUMB_MAX_BYTES: usize = 36_000;
/// Pictures bigger than this aren't opened for a thumbnail (it'd take long; the file still goes).
const MAX_SOURCE_BYTES: u64 = 40 * 1024 * 1024;
/// GIFs up to this size are downloaded by themselves, to play in the chat.
pub const GIF_AUTO_BYTES: u64 = 8 * 1024 * 1024;
const MAX_GIF_FRAMES: usize = 400;

pub fn is_image(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    [".jpg", ".jpeg", ".png", ".gif", ".webp", ".bmp"].iter().any(|e| n.ends_with(e))
}

pub fn is_gif(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with(".gif")
}

/// A shared picture's thumbnail: `data:image/jpeg;base64,…` and the picture's size. None when
/// it's not a picture we can read.
pub fn thumbnail(path: &Path) -> Option<(String, u32, u32)> {
    if !is_image(&path.to_string_lossy()) || std::fs::metadata(path).ok()?.len() > MAX_SOURCE_BYTES {
        return None;
    }
    let mut reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(512 * 1024 * 1024);
    reader.limits(limits);
    let picture = reader.decode().ok()?; // a GIF: its first frame
    let (w, h) = (picture.width(), picture.height());
    let mut side = THUMB_SIDE;
    loop {
        let small = on_white(&picture.thumbnail(side, side));
        for quality in [80, 65, 50] {
            let mut jpeg = Vec::new();
            let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, quality);
            small.write_with_encoder(encoder).ok()?;
            if jpeg.len() <= THUMB_MAX_BYTES {
                let b64 = base64::engine::general_purpose::STANDARD.encode(&jpeg);
                return Some((format!("data:image/jpeg;base64,{b64}"), w, h));
            }
        }
        if side <= 120 {
            return None;
        }
        side = side * 3 / 4;
    }
}

/// JPEG has no transparency: see-through parts become white, as most viewers show them.
fn on_white(img: &DynamicImage) -> DynamicImage {
    let rgba = img.to_rgba8();
    let mut out = image::RgbImage::new(rgba.width(), rgba.height());
    for (o, p) in out.pixels_mut().zip(rgba.pixels()) {
        let a = p[3] as u32;
        *o = image::Rgb([0, 1, 2].map(|c| ((p[c] as u32 * a + 255 * (255 - a)) / 255) as u8));
    }
    DynamicImage::ImageRgb8(out)
}

/// A thumbnail from a chat message, as the window shows it. Only JPEG data URLs are taken.
pub fn decode_thumb(data_url: &str) -> Option<slint::Image> {
    let b64 = data_url.strip_prefix("data:image/jpeg;base64,")?;
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
    let img = image::load_from_memory_with_format(&bytes, image::ImageFormat::Jpeg).ok()?;
    if img.width() > 1024 || img.height() > 1024 {
        return None;
    }
    Some(slint::Image::from_rgba8(buffer(&img.to_rgba8())))
}

/// A downloaded GIF's frames (scaled down to the chat's size) and how long each shows. Read
/// off the window's thread; `slint::Image`s are made from the buffers on it.
pub fn gif_frames(path: &Path) -> Option<Vec<(SharedPixelBuffer<Rgba8Pixel>, Duration)>> {
    let file = std::io::BufReader::new(std::fs::File::open(path).ok()?);
    let decoder = image::codecs::gif::GifDecoder::new(file).ok()?;
    let mut frames = Vec::new();
    for frame in decoder.into_frames().take(MAX_GIF_FRAMES) {
        let frame = frame.ok()?;
        let (n, d) = frame.delay().numer_denom_ms();
        // browsers show "0 ms" frames at 100 ms; so do we
        let ms = if n == 0 { 100 } else { (n / d.max(1)).max(20) };
        let img = DynamicImage::ImageRgba8(frame.into_buffer()).thumbnail(THUMB_SIDE, THUMB_SIDE);
        frames.push((buffer(&img.to_rgba8()), Duration::from_millis(ms as u64)));
    }
    (!frames.is_empty()).then_some(frames)
}

fn buffer(img: &RgbaImage) -> SharedPixelBuffer<Rgba8Pixel> {
    SharedPixelBuffer::clone_from_slice(img.as_raw(), img.width(), img.height())
}

/// How big a picture shows in the chat: at most 320×240, never bigger than it is.
pub fn display_size(w: u32, h: u32) -> (f32, f32) {
    if w == 0 || h == 0 {
        return (0.0, 0.0);
    }
    let scale = (320.0 / w as f32).min(240.0 / h as f32).min(1.0);
    ((w as f32 * scale).round(), (h as f32 * scale).round())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbnails_are_small_jpegs_that_read_back() {
        let dir = std::env::temp_dir().join(format!("hotaru-thumb-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // a big noisy picture: the worst case for JPEG size
        let mut img = RgbaImage::new(2400, 1600);
        for (x, y, p) in img.enumerate_pixels_mut() {
            *p = image::Rgba([((x * 7) ^ (y * 13)) as u8, (x * y) as u8, (x + y * 3) as u8, if x < 100 { 0 } else { 255 }]);
        }
        let path = dir.join("big.png");
        img.save(&path).unwrap();
        let (url, w, h) = thumbnail(&path).expect("a thumbnail");
        assert_eq!((w, h), (2400, 1600));
        assert!(url.starts_with("data:image/jpeg;base64,"));
        assert!(url.len() < 50_000, "{} bytes", url.len());
        let shown = decode_thumb(&url).expect("reads back");
        assert!(shown.size().width <= 320 && shown.size().height <= 320);
        assert!(thumbnail(&dir.join("notes.txt")).is_none());
        assert!(decode_thumb("data:image/png;base64,AAAA").is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn display_sizes_fit() {
        assert_eq!(display_size(1920, 1080), (320.0, 180.0));
        assert_eq!(display_size(1080, 1920), (135.0, 240.0));
        assert_eq!(display_size(100, 50), (100.0, 50.0));
    }
}
