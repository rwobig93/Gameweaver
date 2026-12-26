//! Cover and header images of the demo games, drawn from plain shapes: our own placeholders,
//! with no publisher artwork or logos.

use std::io::Cursor;

use anyhow::Context;
use image::{ImageFormat, Rgb, RgbImage};

use crate::catalogue::images::ImageKind;

/// Samples per output pixel in each direction, to smooth the edges.
const SAMPLES: u32 = 2;

/// A colour.
type Colour = [u8; 3];

/// The picture of one game.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Scene {
    /// Rolling hills with round trees.
    Meadow,
    /// A stone keep at dusk.
    Keep,
    /// Dunes under a target.
    Arena,
    /// A sail on the sea.
    Sea,
    /// A ringed planet among stars.
    Orbit,
    /// Peaks with drifting embers.
    Embers,
}

/// A drawing surface addressed in fractions of its width and height; circles keep their shape.
struct Canvas {
    image: RgbImage,
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
impl Canvas {
    fn new(width: u32, height: u32) -> Self {
        Self {
            image: RgbImage::new(width * SAMPLES, height * SAMPLES),
        }
    }

    fn width(&self) -> f32 {
        self.image.width() as f32
    }

    fn height(&self) -> f32 {
        self.image.height() as f32
    }

    /// The shorter side, the unit of radii.
    fn unit(&self) -> f32 {
        self.width().min(self.height())
    }

    /// Colours the samples for which `inside` holds, looking only within `bounds`: left, top,
    /// right and bottom. Small shapes stay cheap that way, also in a debug build.
    fn paint(&mut self, bounds: [f32; 4], inside: impl Fn(f32, f32) -> bool, colour: Colour) {
        let (width, height) = (self.width(), self.height());
        let [left, top, right, bottom] = bounds;
        let span = |from: f32, to: f32, size: f32| {
            (from * size).floor().clamp(0.0, size) as u32
                ..(to * size).ceil().clamp(0.0, size) as u32
        };
        for y in span(top, bottom, height) {
            for x in span(left, right, width) {
                if inside((x as f32 + 0.5) / width, (y as f32 + 0.5) / height) {
                    self.image.put_pixel(x, y, Rgb(colour));
                }
            }
        }
    }

    /// A vertical blend from `top` to `bottom`.
    fn sky(&mut self, top: Colour, bottom: Colour) {
        let height = self.height();
        for (_, y, pixel) in self.image.enumerate_pixels_mut() {
            let t = y as f32 / height;
            *pixel = Rgb(std::array::from_fn(|i| {
                (f32::from(top[i]) * (1.0 - t) + f32::from(bottom[i]) * t) as u8
            }));
        }
    }

    /// A ring between the radii `inner` and `outer`, or a disc when `inner` is zero.
    fn ring(&mut self, x: f32, y: f32, inner: f32, outer: f32, colour: Colour) {
        let (width, height, unit) = (self.width(), self.height(), self.unit());
        let (dx, dy) = (outer * unit / width, outer * unit / height);
        self.paint(
            [x - dx, y - dy, x + dx, y + dy],
            |px, py| {
                let distance = ((px - x) * width).hypot((py - y) * height) / unit;
                distance >= inner && distance <= outer
            },
            colour,
        );
    }

    fn disc(&mut self, x: f32, y: f32, radius: f32, colour: Colour) {
        self.ring(x, y, 0.0, radius, colour);
    }

    fn rect(&mut self, left: f32, top: f32, right: f32, bottom: f32, colour: Colour) {
        self.paint(
            [left, top, right, bottom],
            |x, y| x >= left && x < right && y >= top && y < bottom,
            colour,
        );
    }

    /// The area below the line through `points`, which run from the left edge to the right.
    fn ground(&mut self, points: &[(f32, f32)], colour: Colour) {
        let highest = points.iter().map(|p| p.1).fold(1.0, f32::min);
        self.paint(
            [0.0, highest, 1.0, 1.0],
            |x, y| {
                points.windows(2).any(|pair| {
                    let ((ax, ay), (bx, by)) = (pair[0], pair[1]);
                    x >= ax && x < bx && y >= ay + (by - ay) * (x - ax) / (bx - ax)
                })
            },
            colour,
        );
    }

    /// A wavy surface around `level`.
    fn wave(&mut self, level: f32, depth: f32, turns: f32, shift: f32, colour: Colour) {
        self.paint(
            [0.0, level - depth, 1.0, 1.0],
            |x, y| y >= level + depth * (x * turns * std::f32::consts::TAU + shift).sin(),
            colour,
        );
    }

    /// The averaged image at the size the canvas was made for.
    fn finish(&self) -> RgbImage {
        let (width, height) = (self.image.width() / SAMPLES, self.image.height() / SAMPLES);
        RgbImage::from_fn(width, height, |x, y| {
            let mut sum = [0_u32; 3];
            for dx in 0..SAMPLES {
                for dy in 0..SAMPLES {
                    let pixel = self.image.get_pixel(x * SAMPLES + dx, y * SAMPLES + dy);
                    for (total, part) in sum.iter_mut().zip(pixel.0) {
                        *total += u32::from(part);
                    }
                }
            }
            Rgb(sum.map(|total| (total / (SAMPLES * SAMPLES)) as u8))
        })
    }
}

impl Scene {
    /// Width and height of the image of `kind`.
    pub(super) const fn size(kind: ImageKind) -> (u32, u32) {
        match kind {
            ImageKind::Cover => (600, 900),
            ImageKind::Header => (920, 430),
        }
    }

    pub(super) fn draw(self, kind: ImageKind) -> RgbImage {
        let (width, height) = Self::size(kind);
        let mut canvas = Canvas::new(width, height);
        match self {
            Self::Meadow => meadow(&mut canvas),
            Self::Keep => keep(&mut canvas),
            Self::Arena => arena(&mut canvas),
            Self::Sea => sea(&mut canvas),
            Self::Orbit => orbit(&mut canvas),
            Self::Embers => embers(&mut canvas),
        }
        canvas.finish()
    }

    /// The image of `kind` as a PNG file, the form an upload takes.
    pub(super) fn png(self, kind: ImageKind) -> anyhow::Result<Vec<u8>> {
        let mut bytes = Cursor::new(Vec::new());
        self.draw(kind)
            .write_to(&mut bytes, ImageFormat::Png)
            .context("cannot encode a demo image")?;
        Ok(bytes.into_inner())
    }
}

fn meadow(c: &mut Canvas) {
    c.sky([74, 153, 214], [196, 229, 240]);
    c.disc(0.74, 0.22, 0.11, [255, 226, 122]);
    c.ground(
        &[
            (0.0, 0.62),
            (0.3, 0.48),
            (0.55, 0.6),
            (0.8, 0.5),
            (1.01, 0.58),
        ],
        [116, 176, 92],
    );
    c.ground(
        &[(0.0, 0.7), (0.25, 0.76), (0.6, 0.64), (1.01, 0.78)],
        [72, 140, 74],
    );
    for (x, y, radius) in [(0.18, 0.66, 0.09), (0.3, 0.7, 0.065), (0.78, 0.67, 0.08)] {
        c.rect(x - 0.008, y, x + 0.008, y + 0.13, [104, 74, 52]);
        c.disc(x, y, radius, [38, 104, 66]);
    }
    c.ground(&[(0.0, 0.88), (0.5, 0.82), (1.01, 0.9)], [44, 102, 60]);
}

fn keep(c: &mut Canvas) {
    c.sky([44, 48, 92], [232, 142, 108]);
    c.disc(0.24, 0.24, 0.09, [250, 236, 214]);
    c.ground(&[(0.0, 0.74), (0.5, 0.62), (1.01, 0.76)], [70, 74, 88]);
    let stone = [128, 134, 150];
    let shade = [96, 101, 118];
    c.rect(0.36, 0.46, 0.66, 0.68, stone);
    for (left, top) in [(0.3, 0.36), (0.62, 0.36), (0.46, 0.28)] {
        c.rect(left, top, left + 0.1, 0.68, shade);
        for step in [0.0, 0.04, 0.08] {
            c.rect(left + step, top - 0.03, left + step + 0.022, top, shade);
        }
        c.rect(
            left + 0.038,
            top + 0.07,
            left + 0.062,
            top + 0.13,
            [255, 196, 92],
        );
    }
    c.rect(0.48, 0.57, 0.54, 0.68, [52, 40, 44]);
    c.ground(
        &[(0.0, 0.8), (0.3, 0.7), (0.7, 0.68), (1.01, 0.84)],
        [46, 52, 66],
    );
}

fn arena(c: &mut Canvas) {
    c.sky([190, 82, 56], [246, 184, 92]);
    for (inner, outer, colour) in [
        (0.2, 0.24, [252, 238, 208]),
        (0.11, 0.15, [252, 238, 208]),
        (0.0, 0.055, [86, 38, 44]),
    ] {
        c.ring(0.5, 0.36, inner, outer, colour);
    }
    c.rect(0.497, 0.06, 0.503, 0.2, [86, 38, 44]);
    c.rect(0.497, 0.52, 0.503, 0.66, [86, 38, 44]);
    c.ground(
        &[(0.0, 0.7), (0.35, 0.6), (0.7, 0.76), (1.01, 0.64)],
        [196, 120, 62],
    );
    c.ground(
        &[(0.0, 0.82), (0.3, 0.86), (0.65, 0.72), (1.01, 0.86)],
        [138, 74, 50],
    );
}

fn sea(c: &mut Canvas) {
    c.sky([250, 196, 140], [156, 214, 214]);
    c.disc(0.72, 0.3, 0.13, [255, 238, 190]);
    c.ground(
        &[(0.0, 0.6), (0.14, 0.52), (0.3, 0.6), (1.01, 0.6)],
        [62, 104, 112],
    );
    c.rect(0.0, 0.6, 1.0, 1.0, [44, 142, 154]);
    c.rect(0.397, 0.24, 0.406, 0.66, [70, 52, 48]);
    c.paint(
        [0.41, 0.25, 0.64, 0.64],
        |x, y| (0.25..0.64).contains(&y) && x >= 0.41 && x < 0.41 + (y - 0.25) * 0.55,
        [252, 244, 228],
    );
    c.paint(
        [0.25, 0.34, 0.39, 0.64],
        |x, y| (0.34..0.64).contains(&y) && x < 0.39 && x >= 0.39 - (y - 0.34) * 0.45,
        [214, 92, 74],
    );
    c.paint(
        [0.2, 0.66, 0.62, 0.73],
        |x, y| (0.66..0.73).contains(&y) && (x - 0.41).abs() < 0.2 - (y - 0.66) * 1.1,
        [106, 62, 52],
    );
    c.wave(0.74, 0.012, 3.0, 0.5, [30, 112, 132]);
    c.wave(0.83, 0.016, 2.0, 2.4, [22, 86, 112]);
    c.wave(0.92, 0.018, 2.5, 4.1, [16, 62, 90]);
}

fn orbit(c: &mut Canvas) {
    c.sky([14, 16, 40], [52, 36, 86]);
    for i in 0..70_u16 {
        let (x, y) = (
            (f32::from(i) * 0.618_034).fract(),
            (f32::from(i) * 0.754_877).fract(),
        );
        c.disc(
            x,
            y,
            if i % 7 == 0 { 0.008 } else { 0.004 },
            [220, 226, 255],
        );
    }
    c.disc(0.5, 0.46, 0.27, [108, 92, 190]);
    c.disc(0.46, 0.42, 0.2, [134, 118, 214]);
    let (width, height, unit) = (c.width(), c.height(), c.unit());
    c.paint(
        [0.0, 0.0, 1.0, 1.0],
        |x, y| {
            let (dx, dy) = ((x - 0.5) * width / unit, (y - 0.46) * height / unit);
            let (along, across) = (dx * 0.94 + dy * 0.34, dy * 0.94 - dx * 0.34);
            let distance = (along / 0.43).hypot(across / 0.11);
            // The far half of the ring passes behind the planet.
            (0.86..1.0).contains(&distance) && (across > 0.0 || dx.hypot(dy) > 0.27)
        },
        [112, 214, 214],
    );
    c.disc(0.8, 0.78, 0.07, [240, 168, 96]);
}

fn embers(c: &mut Canvas) {
    c.sky([58, 24, 48], [214, 92, 52]);
    c.disc(0.5, 0.5, 0.2, [255, 190, 96]);
    c.ground(
        &[
            (0.0, 0.66),
            (0.22, 0.42),
            (0.4, 0.64),
            (0.62, 0.36),
            (0.82, 0.6),
            (1.01, 0.46),
        ],
        [112, 46, 58],
    );
    c.ground(
        &[
            (0.0, 0.72),
            (0.34, 0.6),
            (0.52, 0.8),
            (0.76, 0.64),
            (1.01, 0.78),
        ],
        [66, 30, 46],
    );
    c.ground(&[(0.0, 0.86), (0.45, 0.8), (1.01, 0.9)], [38, 20, 34]);
    for i in 0..34_u16 {
        let (x, y) = (
            (f32::from(i) * 0.618_034 + 0.1).fract(),
            (f32::from(i) * 0.414_214).fract(),
        );
        c.disc(
            x,
            0.08 + y * 0.66,
            0.004 + 0.006 * (y * 7.0).fract(),
            [255, 206, 112],
        );
    }
}
