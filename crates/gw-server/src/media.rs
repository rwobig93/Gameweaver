//! Decoding of pictures from outside: uploads, provider pictures and game art.
//!
//! The format is decided by magic bytes, never by a name or a declared type, and the size is
//! checked before any pixel is allocated. Callers encode the result again, so no metadata,
//! trailing data or polyglot content of the original survives and nothing is ever served in the
//! form it arrived in.

use std::io::Cursor;

use image::{DynamicImage, ImageDecoder, ImageError, ImageFormat, ImageReader, Limits};

/// How large a picture may be when decoded.
#[derive(Debug, Clone, Copy)]
pub struct DecodeLimits {
    /// Largest width and height.
    pub max_side: u32,
    /// Most pixels, width times height.
    pub max_pixels: u64,
    /// Most memory the decoder may allocate, in bytes.
    pub max_alloc: u64,
}

/// Why a picture was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DecodeError {
    /// Not a readable PNG, JPEG or WebP picture.
    #[error("not a PNG, JPEG or WebP image")]
    Unsupported,
    /// Wider, taller or with more pixels than allowed.
    #[error("the picture has too many pixels")]
    TooLarge,
}

/// The format of `bytes` by its magic number; SVG and everything else is `None`.
pub fn sniff(bytes: &[u8]) -> Option<ImageFormat> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(ImageFormat::Png)
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(ImageFormat::Jpeg)
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(ImageFormat::WebP)
    } else {
        None
    }
}

fn refused(error: &ImageError) -> DecodeError {
    match error {
        ImageError::Limits(_) => DecodeError::TooLarge,
        _ => DecodeError::Unsupported,
    }
}

/// Decode `bytes` within `limits` and turn the picture upright. CPU bound: call from a blocking
/// context.
pub fn decode(bytes: &[u8], limits: &DecodeLimits) -> Result<DynamicImage, DecodeError> {
    let format = sniff(bytes).ok_or(DecodeError::Unsupported)?;
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut decoder_limits = Limits::default();
    decoder_limits.max_image_width = Some(limits.max_side);
    decoder_limits.max_image_height = Some(limits.max_side);
    decoder_limits.max_alloc = Some(limits.max_alloc);
    reader.limits(decoder_limits);
    let mut decoder = reader.into_decoder().map_err(|e| refused(&e))?;
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > limits.max_pixels {
        return Err(DecodeError::TooLarge);
    }
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut picture = DynamicImage::from_decoder(decoder).map_err(|e| refused(&e))?;
    picture.apply_orientation(orientation);
    Ok(picture)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: DecodeLimits = DecodeLimits {
        max_side: 100,
        max_pixels: 2_000,
        max_alloc: 1024 * 1024,
    };

    fn encoded(width: u32, height: u32, format: ImageFormat) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        DynamicImage::new_rgb8(width, height)
            .write_to(&mut out, format)
            .unwrap();
        out.into_inner()
    }

    #[test]
    fn sides_and_pixels_are_limited() {
        for format in [ImageFormat::Png, ImageFormat::Jpeg, ImageFormat::WebP] {
            assert!(decode(&encoded(40, 50, format), &LIMITS).is_ok());
            for (width, height) in [(101, 1), (1, 101), (50, 41)] {
                assert_eq!(
                    decode(&encoded(width, height, format), &LIMITS).err(),
                    Some(DecodeError::TooLarge),
                    "{format:?} {width}x{height}"
                );
            }
        }
    }

    #[test]
    fn a_claimed_size_is_refused_without_reading_pixels() {
        // Only the PNG header is real: 60,000 x 60,000 pixels would need 14 GB.
        let mut bytes = encoded(10, 10, ImageFormat::Png);
        bytes[16..20].copy_from_slice(&60_000_u32.to_be_bytes());
        bytes[20..24].copy_from_slice(&60_000_u32.to_be_bytes());
        assert!(decode(&bytes, &LIMITS).is_err());
    }

    #[test]
    fn other_formats_are_refused() {
        for bytes in [&b"<svg/>"[..], b"GIF89a", b"BM", b"", b"RIFF\0\0\0\0WAVE"] {
            assert_eq!(decode(bytes, &LIMITS).err(), Some(DecodeError::Unsupported));
        }
    }
}
