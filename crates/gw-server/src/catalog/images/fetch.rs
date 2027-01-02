//! Downloading one picture and turning it into the form that is stored.
//!
//! Every hop of a request must be an `https` URL without credentials or port on an allowed
//! host, and goes through the SSRF-guarded client; redirects are followed here, one at a time,
//! so the same rule applies to each. The body is capped, decoded within limits and encoded
//! again as a JPEG, so the original bytes are never kept.

use std::sync::OnceLock;
use std::time::Duration;

use gw_common::net::{HostAllowlist, NetClient, NetClientBuilder, NetError, SharedAllowlist, Url};
use image::DynamicImage;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;

use super::ImageKind;
use crate::auth::oidc::ALLOWED_PRIVATE_HOSTS;
use crate::catalog::games::ImagePolicy;
use crate::media::{self, DecodeError, DecodeLimits};
use crate::settings::Settings;

/// Largest download and largest upload.
pub const MAX_DOWNLOAD_BYTES: usize = 8 * 1024 * 1024;
/// Most redirects followed.
const MAX_REDIRECTS: usize = 3;
/// Time one request may take.
const TIMEOUT: Duration = Duration::from_secs(10);
const LIMITS: DecodeLimits = DecodeLimits {
    max_side: 8192,
    max_pixels: 16 * 1024 * 1024,
    max_alloc: 128 * 1024 * 1024,
};
const JPEG_QUALITY: u8 = 85;

/// Why an image could not be stored.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ImageError {
    /// The address, a redirect or the address a name resolves to is not allowed.
    #[error("the address or a redirect of it is not allowed")]
    Refused,
    /// No answer.
    #[error("the host could not be reached")]
    Unreachable,
    /// The host answered with a failure.
    #[error("the host answered HTTP {0}")]
    Status(u16),
    /// The file is larger than [`MAX_DOWNLOAD_BYTES`].
    #[error("the file is larger than {} MiB", MAX_DOWNLOAD_BYTES / (1024 * 1024))]
    TooLarge,
    /// The content is no picture in a supported format.
    #[error("the file is not a PNG, JPEG or WebP image")]
    NotAnImage,
    /// The picture has more pixels than allowed.
    #[error(
        "the picture is larger than {} pixels per side or {} megapixels",
        LIMITS.max_side,
        LIMITS.max_pixels / (1024 * 1024)
    )]
    TooManyPixels,
    /// The image store reached its size limit.
    #[error("the image store is full")]
    StoreFull,
    /// The copy could not be written.
    #[error("the image could not be written to the data directory")]
    Storage,
}

impl ImageError {
    /// Stable code for API callers.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Refused => "refused",
            Self::Unreachable => "unreachable",
            Self::Status(_) => "http_status",
            Self::TooLarge => "too_large",
            Self::NotAnImage => "not_an_image",
            Self::TooManyPixels => "too_many_pixels",
            Self::StoreFull => "store_full",
            Self::Storage => "storage_failed",
        }
    }

    /// Whether trying again soon may help: nothing is known to be wrong with the image.
    pub const fn is_transient(&self) -> bool {
        matches!(
            self,
            Self::Unreachable | Self::StoreFull | Self::Storage | Self::Status(429 | 500..=599)
        )
    }

    /// Whether the host gave no answer, or one that says to come back later.
    pub const fn is_silence(&self) -> bool {
        matches!(self, Self::Unreachable | Self::Status(429 | 500..=599))
    }
}

impl From<NetError> for ImageError {
    fn from(error: NetError) -> Self {
        match error {
            NetError::Blocked(_) | NetError::InvalidUrl => Self::Refused,
            NetError::TooLarge(_) => Self::TooLarge,
            _ => Self::Unreachable,
        }
    }
}

impl From<DecodeError> for ImageError {
    fn from(error: DecodeError) -> Self {
        match error {
            DecodeError::Unsupported => Self::NotAnImage,
            DecodeError::TooLarge => Self::TooManyPixels,
        }
    }
}

/// A guarded client that follows no redirects, built on first use.
#[derive(Debug)]
struct Client {
    builder: NetClientBuilder,
    timeout: Duration,
    built: OnceLock<NetClient>,
}

impl Client {
    fn new(builder: NetClientBuilder) -> Self {
        Self {
            builder,
            timeout: TIMEOUT,
            built: OnceLock::new(),
        }
    }

    fn get(&self) -> Result<&NetClient, NetError> {
        if let Some(client) = self.built.get() {
            return Ok(client);
        }
        let client = self
            .builder
            .clone()
            .max_redirects(0)
            .timeout(self.timeout)
            .build()?;
        Ok(self.built.get_or_init(|| client))
    }
}

/// Downloads pictures.
#[derive(Debug)]
pub struct ImageFetcher {
    /// For Steam's hosts; `net.allowed_private_hosts` does not apply to it.
    steam: Client,
    /// For the links admins set.
    custom: Client,
    allow: SharedAllowlist,
    #[cfg(feature = "test-support")]
    loopback_port: Option<u16>,
}

impl Default for ImageFetcher {
    fn default() -> Self {
        let allow = SharedAllowlist::default();
        Self {
            steam: Client::new(NetClientBuilder::new(SharedAllowlist::default())),
            custom: Client::new(NetClientBuilder::new(allow.clone())),
            allow,
            #[cfg(feature = "test-support")]
            loopback_port: None,
        }
    }
}

impl ImageFetcher {
    /// A fetcher whose names resolve through `lookup`. With `loopback_port` a request that
    /// passed every check of its `https` address is sent as plain HTTP to that local port, for
    /// hosts below `*.test` and `*.steamstatic.com`.
    #[cfg(feature = "test-support")]
    pub fn for_tests(
        lookup: &std::sync::Arc<dyn gw_common::net::Lookup>,
        loopback_port: Option<u16>,
    ) -> Self {
        let entries: &[&str] = if loopback_port.is_some() {
            &["*.test", "*.steamstatic.com"]
        } else {
            &[]
        };
        // Two lists, as in production: what is set for links must not reach Steam's client.
        let list = || SharedAllowlist::new(HostAllowlist::parse(entries).0);
        let client =
            |allow| Client::new(NetClientBuilder::new(allow).lookup(std::sync::Arc::clone(lookup)));
        let allow = list();
        Self {
            steam: client(list()),
            custom: client(allow.clone()),
            allow,
            loopback_port,
        }
    }

    /// Give up on a request after `timeout`.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.steam.timeout = timeout;
        self.custom.timeout = timeout;
        self
    }

    /// Follow `net.allowed_private_hosts` for the links admins set.
    fn sync_allowlist(&self, settings: Option<&Settings>) {
        #[cfg(feature = "test-support")]
        if self.loopback_port.is_some() {
            return;
        }
        let entries: Vec<String> = settings
            .and_then(|s| s.get::<Vec<String>>(ALLOWED_PRIVATE_HOSTS).ok())
            .unwrap_or_default();
        let (list, _) = HostAllowlist::parse(&entries);
        if *self.allow.get() != list {
            self.allow.set(list);
        }
    }

    /// The bytes behind one of Steam's image addresses.
    pub async fn steam(&self, url: &str) -> Result<Vec<u8>, ImageError> {
        self.follow(&self.steam, &ImagePolicy::steam(), url).await
    }

    /// The bytes behind an admin's link, which must stay on `ui.allowed_image_hosts`.
    pub async fn custom(
        &self,
        settings: Option<&Settings>,
        url: &str,
    ) -> Result<Vec<u8>, ImageError> {
        self.sync_allowlist(settings);
        let policy = ImagePolicy::from_settings(settings);
        self.follow(&self.custom, &policy, url).await
    }

    fn wire_address(&self, url: &Url) -> String {
        #[cfg(feature = "test-support")]
        if let Some(port) = self.loopback_port {
            let (host, path) = (url.host_str().unwrap_or_default(), url.path());
            let query = url.query().map_or_default(|q| format!("?{q}"));
            return format!("http://{host}:{port}{path}{query}");
        }
        url.to_string()
    }

    async fn follow(
        &self,
        client: &Client,
        policy: &ImagePolicy,
        url: &str,
    ) -> Result<Vec<u8>, ImageError> {
        let client = client.get()?;
        let mut url = Url::parse(url).map_err(|_| ImageError::Refused)?;
        for _ in 0..=MAX_REDIRECTS {
            if !policy.allows(url.as_str()) {
                return Err(ImageError::Refused);
            }
            let reply = client
                .get(&self.wire_address(&url))?
                .send(MAX_DOWNLOAD_BYTES)
                .await?;
            if reply.status.is_success() {
                return Ok(reply.body);
            }
            let target = reply
                .headers
                .get("location")
                .and_then(|value| value.to_str().ok())
                .filter(|_| reply.status.is_redirection());
            let Some(target) = target else {
                return Err(ImageError::Status(reply.status.as_u16()));
            };
            url = url.join(target).map_err(|_| ImageError::Refused)?;
        }
        Err(ImageError::Refused)
    }
}

/// Decode `bytes` and encode them as the JPEG that is stored: upright, at most as large as
/// `kind` allows, without metadata, and cut to the header shape when `crop`. Transparent parts
/// become black. CPU bound: call from a blocking context.
pub fn render(bytes: &[u8], kind: ImageKind, crop: bool) -> Result<Vec<u8>, ImageError> {
    let mut picture = media::decode(bytes, &LIMITS)?;
    if crop {
        picture = crop_to(&picture, 460, 215);
    }
    let (max_width, max_height) = kind.largest();
    if picture.width() > max_width || picture.height() > max_height {
        picture = picture.resize(max_width, max_height, FilterType::Lanczos3);
    }
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY)
        .encode_image(&on_black(&picture))
        .map_err(|_| ImageError::NotAnImage)?;
    Ok(out)
}

/// The largest centered part of `picture` with the shape `wide` to `high`.
fn crop_to(picture: &DynamicImage, wide: u32, high: u32) -> DynamicImage {
    let (width, height) = (picture.width(), picture.height());
    let scaled = |side: u32, by: u32, per: u32| {
        u32::try_from(u64::from(side) * u64::from(by) / u64::from(per)).unwrap_or(side)
    };
    let new_width = width.min(scaled(height, wide, high)).max(1);
    let new_height = height.min(scaled(width, high, wide)).max(1);
    picture.crop_imm(
        (width - new_width) / 2,
        (height - new_height) / 2,
        new_width,
        new_height,
    )
}

fn on_black(picture: &DynamicImage) -> image::RgbImage {
    if !picture.color().has_alpha() {
        return picture.to_rgb8();
    }
    let rgba = picture.to_rgba8();
    image::RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let [red, green, blue, alpha] = rgba.get_pixel(x, y).0;
        let part =
            |value: u8| u8::try_from(u16::from(value) * u16::from(alpha) / 255).unwrap_or(u8::MAX);
        image::Rgb([part(red), part(green), part(blue)])
    })
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use image::ImageFormat;

    use super::*;

    fn png(picture: &DynamicImage) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        picture.write_to(&mut out, ImageFormat::Png).unwrap();
        out.into_inner()
    }

    fn size(bytes: &[u8]) -> (u32, u32) {
        assert_eq!(media::sniff(bytes), Some(ImageFormat::Jpeg));
        let back = image::load_from_memory(bytes).unwrap();
        (back.width(), back.height())
    }

    #[test]
    fn images_shrink_to_their_kind_and_never_grow() {
        let render = |w, h, kind, crop| {
            size(&render(&png(&DynamicImage::new_rgb8(w, h)), kind, crop).unwrap())
        };
        assert_eq!(render(300, 450, ImageKind::Cover, false), (300, 450));
        assert_eq!(render(1200, 1800, ImageKind::Cover, false), (600, 900));
        assert_eq!(render(460, 215, ImageKind::Header, false), (460, 215));
        assert_eq!(render(1840, 860, ImageKind::Header, false), (920, 430));
        // The wide library hero is cut to the header shape.
        assert_eq!(render(1920, 620, ImageKind::Header, true), (920, 430));
        assert_eq!(render(100, 400, ImageKind::Header, true), (100, 46));
    }

    #[test]
    fn the_middle_of_a_hero_stays() {
        let mut wide = image::RgbImage::from_pixel(300, 100, image::Rgb([255, 0, 0]));
        for (x, _, pixel) in wide.enumerate_pixels_mut() {
            if (43..257).contains(&x) {
                *pixel = image::Rgb([0, 0, 255]);
            }
        }
        let bytes = render(
            &png(&DynamicImage::ImageRgb8(wide)),
            ImageKind::Header,
            true,
        )
        .unwrap();
        let back = image::load_from_memory(&bytes).unwrap().to_rgb8();
        for x in [0, back.width() - 1] {
            let [red, _, blue] = back.get_pixel(x, 50).0;
            assert!(blue > 200 && red < 60, "edge {x}: {red} {blue}");
        }
    }

    #[test]
    fn transparent_parts_become_black() {
        let clear = image::RgbaImage::from_pixel(16, 16, image::Rgba([255, 255, 255, 0]));
        let bytes = render(
            &png(&DynamicImage::ImageRgba8(clear)),
            ImageKind::Cover,
            false,
        )
        .unwrap();
        let back = image::load_from_memory(&bytes).unwrap().to_rgb8();
        assert!(back.pixels().all(|p| p.0.iter().all(|v| *v < 8)));
    }

    #[test]
    fn nothing_of_the_original_bytes_survives() {
        let mut bytes = png(&DynamicImage::new_rgb8(32, 32));
        bytes.extend_from_slice(b"TRAILER-POLYGLOT");
        let done = render(&bytes, ImageKind::Cover, false).unwrap();
        assert!(!done.windows(7).any(|w| w == b"TRAILER"));
        assert_eq!(size(&done), (32, 32));
    }

    #[test]
    fn a_decompression_bomb_is_refused_by_its_size() {
        let long = png(&DynamicImage::new_luma8(8200, 8));
        assert_eq!(
            render(&long, ImageKind::Cover, false),
            Err(ImageError::TooManyPixels)
        );
        // Within the side limit: 20 million pixels in a small file.
        let wide = png(&DynamicImage::new_luma8(8000, 2500));
        assert!(wide.len() < 1_000_000, "{} bytes", wide.len());
        assert_eq!(
            render(&wide, ImageKind::Cover, false),
            Err(ImageError::TooManyPixels)
        );
    }

    fn chunk(id: [u8; 4], content: &[u8]) -> Vec<u8> {
        let mut out = id.to_vec();
        out.extend_from_slice(&u32::try_from(content.len()).unwrap().to_le_bytes());
        out.extend_from_slice(content);
        if content.len() % 2 == 1 {
            out.push(0);
        }
        out
    }

    /// An endless WebP animation with one frame of 16 x 16 pixels per color.
    fn animation(colors: &[[u8; 3]]) -> Vec<u8> {
        let mut content = b"WEBP".to_vec();
        // Animation flag, then width and height less one.
        content.extend(chunk(*b"VP8X", &[2, 0, 0, 0, 15, 0, 0, 15, 0, 0]));
        content.extend(chunk(*b"ANIM", &[0; 6]));
        for color in colors {
            let still = image::RgbImage::from_pixel(16, 16, image::Rgb(*color));
            let mut out = Cursor::new(Vec::new());
            DynamicImage::ImageRgb8(still)
                .write_to(&mut out, ImageFormat::WebP)
                .unwrap();
            // Position, size less one, duration and flags, then the frame's own chunk.
            let mut frame = vec![0, 0, 0, 0, 0, 0, 15, 0, 0, 15, 0, 0, 100, 0, 0, 0];
            frame.extend_from_slice(&out.into_inner()[12..]);
            content.extend(chunk(*b"ANMF", &frame));
        }
        chunk(*b"RIFF", &content)
    }

    #[test]
    fn an_animation_becomes_its_first_picture() {
        let bytes = animation(&[[0, 0, 255], [255, 0, 0]]);
        let done = render(&bytes, ImageKind::Cover, false).unwrap();
        assert_eq!(size(&done), (16, 16));
        let [red, _, blue] = image::load_from_memory(&done)
            .unwrap()
            .to_rgb8()
            .get_pixel(8, 8)
            .0;
        assert!(blue > 200 && red < 60, "{red} {blue}");
    }

    #[test]
    fn the_hardest_picture_fits_into_the_space_of_an_upload() {
        // Every channel at random fully on or off leaves nothing to compress.
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        for kind in ImageKind::ALL {
            let (width, height) = kind.largest();
            let noise = image::RgbImage::from_fn(width, height, |_, _| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                image::Rgb([0, 1, 2].map(|bit| if state >> (20 + bit) & 1 == 1 { 255 } else { 0 }))
            });
            let done = render(&png(&DynamicImage::ImageRgb8(noise)), kind, false).unwrap();
            assert!(
                done.len() < gw_db::repo::game_images::MAX_UPLOAD_BYTES,
                "{kind:?}: {} bytes",
                done.len()
            );
        }
    }
}
