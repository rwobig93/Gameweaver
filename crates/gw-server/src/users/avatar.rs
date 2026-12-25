//! Avatar images: the format is decided by magic bytes, the picture is decoded and written
//! again as a PNG of at most 256x256 pixels, so no metadata, trailing data or polyglot
//! content of the upload survives and nothing is ever served in the uploaded form.

use std::io::Cursor;

use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat};
use sha2::{Digest, Sha256};

use crate::error::ApiError;
use crate::media::{self, DecodeLimits};
use crate::settings::{SettingDef, SettingKind, Settings, SettingsRegistry};

/// Setting: largest upload accepted, in bytes.
pub const MAX_BYTES_SETTING: &str = "users.avatar_max_bytes";
/// Upload limit unless the setting says otherwise.
pub const DEFAULT_MAX_BYTES: i64 = 1024 * 1024;
/// Stored width and height cap.
pub const MAX_SIDE: u32 = 256;
/// Larger pictures are refused before any pixel is allocated.
const LIMITS: DecodeLimits = DecodeLimits {
    max_side: 4096,
    max_pixels: 4096 * 4096,
    max_alloc: 128 * 1024 * 1024,
};
/// Content type of every stored avatar.
pub const CONTENT_TYPE: &str = "image/png";

/// Register the avatar setting.
pub fn register_settings(registry: &mut SettingsRegistry) {
    registry.add(SettingDef::new(
        MAX_BYTES_SETTING,
        SettingKind::Int {
            min: 16 * 1024,
            max: 16 * 1024 * 1024,
        },
        serde_json::json!(DEFAULT_MAX_BYTES),
        "Largest avatar upload accepted, in bytes",
    ));
}

/// The upload limit in force.
pub fn max_bytes(settings: Option<&Settings>) -> u64 {
    settings
        .and_then(|s| s.get::<i64>(MAX_BYTES_SETTING).ok())
        .and_then(|v| u64::try_from(v).ok())
        .unwrap_or(DEFAULT_MAX_BYTES.unsigned_abs())
}

/// A re-encoded avatar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Processed {
    /// The PNG bytes.
    pub bytes: Vec<u8>,
    /// Strong validator: the quoted SHA-256 of `bytes`.
    pub etag: String,
}

/// Validate and re-encode an upload. CPU bound: call from a blocking context.
pub fn process(bytes: &[u8]) -> Result<Processed, ApiError> {
    let mut picture = media::decode(bytes, &LIMITS).map_err(|_| {
        ApiError::Validation("the avatar must be a PNG, JPEG or WebP image".to_owned())
    })?;
    if picture.width() > MAX_SIDE || picture.height() > MAX_SIDE {
        picture = picture.resize(MAX_SIDE, MAX_SIDE, FilterType::Lanczos3);
    }
    let mut out = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(picture.to_rgba8())
        .write_to(&mut out, ImageFormat::Png)
        .map_err(ApiError::internal)?;
    let bytes = out.into_inner();
    let etag = format!("\"{}\"", hex(&Sha256::digest(&bytes)));
    Ok(Processed { bytes, etag })
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(width: u32, height: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(width, height, image::Rgba([10, 200, 30, 255]));
        let mut out = Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(img)
            .write_to(&mut out, ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    #[test]
    fn large_images_shrink_to_the_cap() {
        let done = process(&png(600, 300)).unwrap();
        let back = image::load_from_memory(&done.bytes).unwrap();
        assert_eq!((back.width(), back.height()), (256, 128));
        assert!(done.etag.starts_with('"') && done.etag.ends_with('"'));
    }

    #[test]
    fn small_images_keep_their_size() {
        let done = process(&png(20, 10)).unwrap();
        let back = image::load_from_memory(&done.bytes).unwrap();
        assert_eq!((back.width(), back.height()), (20, 10));
    }

    #[test]
    fn svg_and_unknown_content_is_refused() {
        for body in [
            &b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>"[..],
            b"<?xml version=\"1.0\"?><svg/>",
            b"GIF89a",
            b"",
        ] {
            assert!(process(body).is_err());
        }
    }

    #[test]
    fn truncated_image_is_refused() {
        let mut bytes = png(40, 40);
        bytes.truncate(bytes.len() / 2);
        assert!(process(&bytes).is_err());
    }

    #[test]
    fn text_chunks_and_trailing_data_do_not_survive() {
        let mut bytes = png(8, 8);
        // Insert a tEXt chunk after the signature and IHDR (8 + 25 bytes) with a bad CRC;
        // decoders skip it, and the re-encode must not carry it.
        let marker = b"GWMARKER-metadata";
        let mut chunk = Vec::new();
        chunk.extend_from_slice(&u32::try_from(marker.len()).unwrap().to_be_bytes());
        chunk.extend_from_slice(b"tEXt");
        chunk.extend_from_slice(marker);
        chunk.extend_from_slice(&[0, 0, 0, 0]);
        bytes.splice(33..33, chunk);
        bytes.extend_from_slice(b"TRAILER-POLYGLOT");
        let attempt = process(&bytes);
        if let Ok(done) = attempt {
            assert!(!done.bytes.windows(marker.len()).any(|w| w == marker));
            assert!(!done.bytes.windows(7).any(|w| w == b"TRAILER"));
        }
    }

    #[test]
    fn jpeg_exif_is_dropped() {
        let img =
            DynamicImage::ImageRgb8(image::RgbImage::from_pixel(32, 32, image::Rgb([1, 2, 3])));
        let mut jpeg = Cursor::new(Vec::new());
        img.write_to(&mut jpeg, ImageFormat::Jpeg).unwrap();
        let mut bytes = jpeg.into_inner();
        let mut exif = b"\xFF\xE1".to_vec();
        let payload = b"Exif\0\0GWEXIF-secret-gps";
        exif.extend_from_slice(&u16::try_from(payload.len() + 2).unwrap().to_be_bytes());
        exif.extend_from_slice(payload);
        bytes.splice(2..2, exif);
        let done = process(&bytes).unwrap();
        assert!(!done.bytes.windows(5).any(|w| w == b"GWEXIF"));
        assert!(!done.bytes.windows(4).any(|w| w == b"Exif"));
        assert_eq!(media::sniff(&done.bytes), Some(ImageFormat::Png));
    }
}
