//! The candidate window's software renderer.
//!
//! Everything is blended straight into the window's premultiplied BGRA bitmap: the panel, its outline and shadow are
//! signed distances to rounded rectangles, and text is DirectWrite glyph coverage blended with the contrast
//! enhancement and alpha correction Direct2D applies to grayscale text, so it looks the same as Direct2D drew it.
//! There is no render target, so a frame has no rasterizer setup and starts no worker threads.

use std::{cell::RefCell, collections::HashMap, hash::{Hash, Hasher}};
use windows::{
    core::*,
    Win32::{
        Foundation::{DWRITE_E_NOCOLOR, E_POINTER, RECT},
        Graphics::{
            Direct2D::{Common::*, *},
            DirectWrite::*,
            Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
        },
    },
};
use windows_numerics::{Matrix3x2, Vector2};

/// A pixel rectangle, right and bottom exclusive.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    /// The pixels whose centres lie inside the rectangle.
    pub fn covering(left: f32, top: f32, right: f32, bottom: f32) -> Self {
        Self { left: left.round() as i32, top: top.round() as i32, right: right.round() as i32, bottom: bottom.round() as i32 }
    }
    /// The overlap, empty (right at left, bottom at top) when there is none.
    pub fn and(self, other: Self) -> Self {
        let (left, top) = (self.left.max(other.left), self.top.max(other.top));
        Self { left, top, right: self.right.min(other.right).max(left), bottom: self.bottom.min(other.bottom).max(top) }
    }
}

/// A rounded rectangle in pixels.
#[derive(Clone, Copy, Debug)]
pub(super) struct Shape {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub radius: f32,
}

/// Signed distance from a pixel centre to a rounded rectangle, split so a row computes its vertical part once.
#[derive(Clone, Copy)]
struct Distance {
    cx: f32,
    hx: f32,
    radius: f32,
}

impl Shape {
    fn half(&self) -> (f32, f32, f32) {
        let (hx, hy) = ((self.right - self.left) * 0.5, (self.bottom - self.top) * 0.5);
        // Direct2D clamps the radius to half the rectangle.
        (hx, hy, self.radius.min(hx).min(hy).max(0.0))
    }
    /// The horizontal part of the distance and the row's vertical term `qy` for pixel row centre `y`.
    fn row(&self, y: f32) -> (Distance, f32) {
        let (hx, hy, radius) = self.half();
        let qy = (y - (self.top + self.bottom) * 0.5).abs() - hy + radius;
        (Distance { cx: (self.left + self.right) * 0.5, hx, radius }, qy)
    }
    #[cfg(test)]
    fn distance(&self, x: f32, y: f32) -> f32 {
        let (d, qy) = self.row(y);
        d.at(x, qy)
    }
}

impl Distance {
    #[inline(always)]
    fn at(&self, x: f32, qy: f32) -> f32 {
        let qx = (x - self.cx).abs() - self.hx + self.radius;
        let (ox, oy) = (qx.max(0.0), qy.max(0.0));
        (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - self.radius
    }
}

/// Area of a pixel inside a filled edge at signed distance `d`.
#[inline(always)]
fn fill(d: f32) -> f32 {
    (0.5 - d).clamp(0.0, 1.0)
}

/// Area of a pixel inside a stroke of `width` centred on the outline.
#[inline(always)]
fn stroke(d: f32, width: f32) -> f32 {
    ((d + 0.5).min(width * 0.5) - (d - 0.5).max(-width * 0.5)).clamp(0.0, 1.0)
}

/// A colour premultiplied and scaled to 0..255.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Ink([f32; 4]);

impl Ink {
    pub fn new(color: D2D1_COLOR_F) -> Self {
        let a = color.a.clamp(0.0, 1.0) * 255.0;
        Self([color.r * a, color.g * a, color.b * a, a])
    }
    fn packed(self) -> u32 {
        pack(self.0)
    }
}

/// Each channel of a packed pixel times `a / 255`, rounded.
#[inline(always)]
fn scale(c: u32, a: u32) -> u32 {
    let rb = (c & 0x00ff_00ff) * a + 0x0080_0080;
    let ag = ((c >> 8) & 0x00ff_00ff) * a + 0x0080_0080;
    (((rb + ((rb >> 8) & 0x00ff_00ff)) >> 8) & 0x00ff_00ff) | ((ag + ((ag >> 8) & 0x00ff_00ff)) & 0xff00_ff00)
}

/// Premultiplied `src` over `dst`.
#[inline(always)]
fn blend(dst: u32, src: u32) -> u32 {
    src + scale(dst, 255 - (src >> 24))
}

/// Each channel of the pixels in `a` toward those in `b` by the pixel's weight in 1/256, rounded down; two channels
/// to a 32-bit lane.
fn mix(out: &mut [u32], a: &[u32], b: &[u32], weights: impl Iterator<Item = u32>) {
    for (((o, a), b), f) in out.iter_mut().zip(a).zip(b).zip(weights) {
        let g = 256 - f;
        let rb = (((a & 0x00ff_00ff) * g + (b & 0x00ff_00ff) * f) >> 8) & 0x00ff_00ff;
        let ag = (((a >> 8) & 0x00ff_00ff) * g + ((b >> 8) & 0x00ff_00ff) * f) & 0xff00_ff00;
        *o = rb | ag;
    }
}

#[inline(always)]
fn byte(cover: f32) -> u32 {
    (cover * 255.0 + 0.5) as u32
}

#[inline(always)]
fn pack(c: [f32; 4]) -> u32 {
    let byte = |v: f32| (v + 0.5).clamp(0.0, 255.0) as u32;
    byte(c[3]) << 24 | byte(c[0]) << 16 | byte(c[1]) << 8 | byte(c[2])
}

#[inline(always)]
fn over(dst: [f32; 4], ink: Ink, cover: f32) -> [f32; 4] {
    let k = 1.0 - ink.0[3] * cover / 255.0;
    [ink.0[0] * cover + dst[0] * k, ink.0[1] * cover + dst[1] * k, ink.0[2] * cover + dst[2] * k, ink.0[3] * cover + dst[3] * k]
}

/// The window bitmap: premultiplied BGRA rows, `stride` pixels apart.
pub(super) struct Canvas<'a> {
    pixels: &'a mut [u32],
    stride: usize,
    width: i32,
    height: i32,
}

impl<'a> Canvas<'a> {
    pub fn new(pixels: &'a mut [u32], stride: usize, width: i32, height: i32) -> Self {
        assert!(width >= 0 && height >= 0 && width as usize <= stride && pixels.len() >= stride * height as usize);
        Self { pixels, stride, width, height }
    }
    pub fn bounds(&self) -> Rect {
        Rect { left: 0, top: 0, right: self.width, bottom: self.height }
    }
    fn row(&mut self, y: i32) -> &mut [u32] {
        let start = y as usize * self.stride;
        &mut self.pixels[start..start + self.width as usize]
    }
    /// Blends `ink` over the rounded rectangle, anti-aliased, inside `clip`.
    pub fn fill(&mut self, clip: Rect, shape: Shape, ink: Ink) {
        let area = Rect {
            left: (shape.left - 0.5).floor() as i32,
            top: (shape.top - 0.5).floor() as i32,
            right: (shape.right + 0.5).ceil() as i32,
            bottom: (shape.bottom + 0.5).ceil() as i32,
        }
        .and(clip)
        .and(self.bounds());
        let source = ink.packed();
        let (hx, _, radius) = shape.half();
        let cx = (shape.left + shape.right) * 0.5;
        // Pixel centres between the corners' centres are as far from the outline as the row is from the top or bottom
        // edge, so each row covers them alike; only the corners need each pixel's distance.
        let inner = hx - radius;
        let (first, last) = if radius >= 0.5 {
            (((cx - inner - 0.5).ceil() as i32).max(area.left), ((cx + inner - 0.5).floor() as i32 + 1).min(area.right))
        } else {
            (area.right, area.right)
        };
        let last = last.max(first);
        for y in area.top..area.bottom {
            let (distance, qy) = shape.row(y as f32 + 0.5);
            let row = self.row(y);
            for x in (area.left..first).chain(last..area.right) {
                let cover = byte(fill(distance.at(x as f32 + 0.5, qy)));
                if cover > 0 {
                    row[x as usize] = blend(row[x as usize], scale(source, cover));
                }
            }
            let cover = if qy > 0.0 { byte(fill(qy - radius)) } else { 255 };
            let middle = &mut row[first as usize..last as usize];
            match (cover, source >> 24) {
                (0, _) => {}
                (255, 255) => middle.fill(source),
                _ => {
                    let source = scale(source, cover);
                    middle.iter_mut().for_each(|p| *p = blend(*p, source));
                }
            }
        }
    }
    /// Blends `ink` over an axis-aligned rectangle whose edges may fall between pixels.
    pub fn rectangle(&mut self, clip: Rect, left: f32, top: f32, right: f32, bottom: f32, ink: Ink) {
        let area = Rect { left: left.floor() as i32, top: top.floor() as i32, right: right.ceil() as i32, bottom: bottom.ceil() as i32 }
            .and(clip)
            .and(self.bounds());
        let source = ink.packed();
        let span = |a: f32, b: f32, i: i32| (b.min(i as f32 + 1.0) - a.max(i as f32)).clamp(0.0, 1.0);
        for y in area.top..area.bottom {
            let vertical = span(top, bottom, y);
            let row = self.row(y);
            for x in area.left..area.right {
                let cover = byte(vertical * span(left, right, x));
                if cover > 0 {
                    row[x as usize] = blend(row[x as usize], scale(source, cover));
                }
            }
        }
    }
    /// Covers the canvas with `source`, premultiplied rows `width` pixels long, shrunk by `scale` toward `anchor` and
    /// filtered bilinearly; where it does not reach is transparent.
    pub fn scaled(&mut self, source: &[u32], width: i32, height: i32, anchor: (f32, f32), scale: f32) {
        // Where a pixel's centre falls in the source: the pixel left of or above it and the weight of the next, in
        // 1/256. A position outside takes a transparent pixel.
        let place = |q: i32, anchor: f32| {
            let p = ((anchor + (q as f32 + 0.5 - anchor) / scale - 0.5) * 256.0).round() as i32;
            (p >> 8, (p & 255) as u32)
        };
        // Each row is first blended between its two source rows into `line`, padded with a transparent pixel on
        // either side, then across. Across, the columns fall into runs whose pixels step through `line` one at a
        // time: each run's columns and the pixel in `line` its first one starts from.
        let (mut weights, mut runs) = (Vec::with_capacity(self.width as usize), Vec::<(usize, usize, usize)>::new());
        for x in 0..self.width as usize {
            let (i, f) = match place(x as i32, anchor.0) {
                (sx, f) if (-1..width).contains(&sx) => ((sx + 1) as usize, f),
                _ => (0, 0),
            };
            weights.push(f);
            match runs.last_mut() {
                Some((first, end, start)) if *start + (x - *first) == i => *end = x + 1,
                _ => runs.push((x, x + 1, i)),
            }
        }
        let (mut line, blank) = (vec![0u32; width as usize + 2], vec![0u32; width as usize]);
        let row = |y: i32| (0..height).contains(&y).then(|| &source[(y * width) as usize..][..width as usize]);
        for y in 0..self.height {
            let (sy, fy) = place(y, anchor.1);
            let out = self.row(y);
            let (upper, lower) = (row(sy), row(sy + 1));
            if upper.is_none() && lower.is_none() {
                out.fill(0);
                continue;
            }
            let (upper, lower) = (upper.unwrap_or(&blank), lower.unwrap_or(&blank));
            mix(&mut line[1..=width as usize], upper, lower, std::iter::repeat(fy));
            for &(first, end, start) in &runs {
                let n = end - first;
                mix(&mut out[first..end], &line[start..][..n], &line[start + 1..][..n], weights[first..end].iter().copied());
            }
        }
    }
    /// Blends premultiplied pixels whose top-left is at `(left, top)`.
    fn sprite(&mut self, clip: Rect, left: i32, top: i32, width: i32, pixels: &[u32]) {
        let height = pixels.len() as i32 / width.max(1);
        let area = Rect { left, top, right: left + width, bottom: top + height }.and(clip).and(self.bounds());
        if area.left == area.right {
            return;
        }
        for y in area.top..area.bottom {
            let source = &pixels[((y - top) * width + area.left - left) as usize..];
            let row = &mut self.row(y)[area.left as usize..area.right as usize];
            for (pixel, s) in row.iter_mut().zip(source) {
                if s >> 24 != 0 {
                    *pixel = blend(*pixel, *s);
                }
            }
        }
    }
    /// Blends an 8-bit coverage mask whose top-left pixel is at `(left, top)`, each coverage value standing for the
    /// premultiplied pixel `colors` holds for it.
    fn mask(&mut self, clip: Rect, left: i32, top: i32, width: i32, coverage: &[u8], colors: &[u32; 256]) {
        let height = coverage.len() as i32 / width.max(1);
        let area = Rect { left, top, right: left + width, bottom: top + height }.and(clip).and(self.bounds());
        if area.left == area.right {
            return;
        }
        for y in area.top..area.bottom {
            let source = &coverage[((y - top) * width + area.left - left) as usize..];
            let row = &mut self.row(y)[area.left as usize..area.right as usize];
            for (pixel, c) in row.iter_mut().zip(source) {
                if *c != 0 {
                    *pixel = blend(*pixel, colors[*c as usize]);
                }
            }
        }
    }
}

/// The panel's surface: its soft shadow, background, hairline outline and light top edge, all in pixels.
pub(super) struct Chrome {
    pub panel: Shape,
    /// Pixels per DIP.
    pub scale: f32,
    pub shadow: f32,
    pub background: D2D1_COLOR_F,
    pub border: D2D1_COLOR_F,
    pub edge: D2D1_COLOR_F,
}

#[derive(Clone, Copy)]
enum Paint {
    Fill,
    Stroke(f32),
}

/// A layer of the panel's surface over its shadow.
#[derive(Clone, Copy)]
struct Layer {
    shape: Shape,
    paint: Paint,
    ink: Ink,
    /// Rows from here down do not show the layer.
    below: f32,
}

/// One of the shadow's black rectangles.
#[derive(Clone, Copy)]
struct Shadow {
    shape: Shape,
    alpha: f32,
}

impl Chrome {
    fn shadows(&self) -> Vec<Shadow> {
        let (p, s) = (self.panel, self.scale);
        if self.shadow <= 0.0 {
            return Vec::new();
        }
        // Stacked, widening rounded rectangles under the panel, offset downward: each wider and fainter, so the edges
        // fade out like a blur, and a tight one along the outline.
        const LAYERS: usize = 12;
        let at = |l: f32, t: f32, r: f32, b: f32, radius: f32| Shape { left: p.left + l, top: p.top + t, right: p.right + r, bottom: p.bottom + b, radius };
        (1..LAYERS)
            .map(|i| {
                let f = i as f32 / LAYERS as f32;
                let spread = 14.0 * f * s;
                Shadow { shape: at(-spread, 3.0 * s - spread * 0.7, spread, 3.0 * s + spread, p.radius + spread), alpha: self.shadow * 0.09 * (1.0 - f) }
            })
            .chain([Shadow { shape: at(-0.5 * s, 0.0, 0.5 * s, s, p.radius + 0.5 * s), alpha: self.shadow * 0.25 }])
            .collect()
    }

    fn surface(&self) -> Vec<Layer> {
        let (p, s, r) = (self.panel, self.scale, self.panel.radius);
        let inset = |by: f32| Shape { left: p.left + by, top: p.top + by, right: p.right - by, bottom: p.bottom - by, radius: r - by };
        let mut layers = vec![
            Layer { shape: p, paint: Paint::Fill, ink: Ink::new(self.background), below: f32::INFINITY },
            Layer { shape: inset(0.25 * s), paint: Paint::Stroke(0.5 * s), ink: Ink::new(self.border), below: f32::INFINITY },
        ];
        if self.edge.a > 0.0 {
            // Light top edge: the upper part of an inset outline.
            layers.push(Layer {
                shape: inset(s),
                paint: Paint::Stroke(s),
                ink: Ink::new(self.edge),
                below: (p.top + ((p.bottom - p.top) / 2.0).min(r)).round(),
            });
        }
        layers
    }

    /// Pixels `x0..x0 + out.len()` of the row centred on `cy`. `light` is scratch space.
    fn span(shadows: &[Shadow], surface: &[(Layer, Distance, f32)], cy: f32, x0: i32, out: &mut [u32], light: &mut Vec<f32>) {
        let start = x0 as f32 + 0.5;
        // What the shadow lets through: each black layer multiplies it by (1 - alpha * coverage).
        light.clear();
        light.resize(out.len(), 1.0);
        for shadow in shadows {
            let (d, qy) = shadow.shape.row(cy);
            if qy - d.radius >= 0.5 {
                continue;
            }
            let (oy2, a) = (qy.max(0.0) * qy.max(0.0), shadow.alpha);
            for (i, light) in light.iter_mut().enumerate() {
                let qx = (start + i as f32 - d.cx).abs() - d.hx + d.radius;
                let ox = qx.max(0.0);
                let distance = (ox * ox + oy2).sqrt() + qx.max(qy).min(0.0) - d.radius;
                *light *= 1.0 - a * (0.5 - distance).max(0.0).min(1.0);
            }
        }
        for (i, (pixel, light)) in out.iter_mut().zip(light.iter()).enumerate() {
            let x = start + i as f32;
            let mut c = [0.0, 0.0, 0.0, (1.0 - light) * 255.0];
            for (layer, d, qy) in surface {
                if cy >= layer.below {
                    continue;
                }
                let distance = d.at(x, *qy);
                let cover = match layer.paint {
                    Paint::Fill => fill(distance),
                    Paint::Stroke(w) => stroke(distance, w),
                };
                if cover > 0.0 {
                    c = over(c, layer.ink, cover);
                }
            }
            *pixel = pack(c);
        }
    }

    /// Writes every pixel of the canvas: the panel surface where it reaches, transparent elsewhere.
    ///
    /// A panel whose left and right sides mirror each other about a pixel boundary keeps its rows in `kept`: rows
    /// above the straight band depend only on the top edge and rows below it only on the bottom edge, so a later frame
    /// of another width or height copies them.
    pub fn draw(&self, canvas: &mut Canvas, kept: &mut Backdrop) {
        let (shadows, surface) = (self.shadows(), self.surface());
        let shapes: Vec<Shape> = shadows.iter().map(|s| s.shape).chain(surface.iter().map(|l| l.shape)).collect();
        let (width, height) = (canvas.width, canvas.height);
        let low = |f: fn(&Shape) -> f32| shapes.iter().map(f).fold(f32::MAX, f32::min);
        let high = |f: fn(&Shape) -> f32| shapes.iter().map(f).fold(f32::MIN, f32::max);
        // Every pixel outside this is transparent.
        let reach = Rect {
            left: (low(|s| s.left) - 0.5).floor() as i32,
            top: (low(|s| s.top) - 0.5).floor() as i32,
            right: (high(|s| s.right) + 0.5).ceil() as i32,
            bottom: (high(|s| s.bottom) + 0.5).ceil() as i32,
        };
        // Between these columns every shape has a straight vertical edge, so a pixel there depends only on its row; the
        // rows of the band between these are all alike.
        let (inner_left, inner_right) = (high(|s| s.left + s.half().2), low(|s| s.right - s.half().2));
        let (straight_top, straight_bottom) = (high(|s| s.top + s.half().2), low(|s| s.bottom - s.half().2));
        let band = ((straight_top - 0.5).ceil() as i32, (straight_bottom - 0.5).floor() as i32);
        let mut rows = Rows { shadows: &shadows, surface: &surface, rows: Vec::with_capacity(surface.len()), light: Vec::new(), cy: 0.0 };
        let left_end = inner_left.ceil() as i32 + 1;
        let axis = self.panel.left + self.panel.right;
        let mirrored = axis.fract() == 0.0
            && (0..=width).contains(&left_end)
            && 2 * left_end <= axis as i32
            && (reach.left >= 0 || width as f32 <= axis);
        if !mirrored {
            let right_start = if inner_left < inner_right { (inner_right.floor() as i32 - 1).clamp(0, width) } else { width };
            let left_end = left_end.clamp(0, right_start);
            let mut first_straight: Option<usize> = None;
            for y in 0..height {
                if y < reach.top || y >= reach.bottom {
                    canvas.row(y).fill(0);
                    continue;
                }
                if (band.0..=band.1).contains(&y) {
                    if let Some(from) = first_straight {
                        canvas.pixels.copy_within(from..from + width as usize, y as usize * canvas.stride);
                        continue;
                    }
                    first_straight = Some(y as usize * canvas.stride);
                }
                rows.at(y);
                let row = canvas.row(y);
                let (left, rest) = row.split_at_mut(left_end as usize);
                let (middle, right) = rest.split_at_mut((right_start - left_end) as usize);
                rows.span(0, left);
                if let Some(first) = middle.first_mut() {
                    rows.span(left_end, std::slice::from_mut(first));
                    let value = *first;
                    middle.fill(value);
                }
                rows.span(right_start, right);
            }
            return;
        }
        let p = self.panel;
        let mut look = vec![p.left, p.radius, self.scale, self.shadow];
        look.extend(shapes.iter().map(|s| s.half().2));
        look.extend([self.background, self.border, self.edge].iter().flat_map(|c| [c.r, c.g, c.b, c.a]));
        let key = |anchor: &[f32]| look.iter().chain(anchor).map(|v| v.to_bits()).collect::<Vec<u32>>();
        let below: Vec<f32> = surface.iter().map(|l| l.below - p.top).collect();
        let (top, bottom) = (p.top.floor() as i32, p.bottom.floor() as i32);
        let split = band.0 <= band.1;
        if split {
            let mut anchor = vec![p.top.fract()];
            anchor.extend(&below);
            kept.top.keep(&mut rows, key(&anchor), reach.top..band.0 + 1, top, left_end);
            kept.bottom.keep(&mut rows, key(&[p.bottom.fract()]), band.1 + 1..reach.bottom, bottom, left_end);
        } else {
            let mut anchor = vec![p.top, p.bottom];
            anchor.extend(&below);
            kept.top.keep(&mut rows, key(&anchor), reach.top..reach.bottom, 0, left_end);
        }
        let (axis, columns) = (axis as i32, left_end as usize);
        let right_start = ((axis - left_end) as usize).min(width as usize);
        let mirror_end = (axis as usize).min(width as usize);
        for y in 0..height {
            let (strip, index) = match () {
                _ if !split => (&kept.top, y),
                _ if y <= band.1 => (&kept.top, y.min(band.0) - top),
                _ => (&kept.bottom, y - bottom),
            };
            let row = canvas.row(y);
            let Some((left, middle)) = strip.row(index) else {
                row.fill(0);
                continue;
            };
            row[..columns].copy_from_slice(left);
            row[columns..right_start].fill(middle);
            // Column `x` mirrors column `axis - 1 - x`; past the axis are the mirror images of columns left of the
            // canvas, which the surface does not reach.
            for (pixel, value) in row[right_start..mirror_end].iter_mut().zip(left.iter().rev()) {
                *pixel = *value;
            }
            row[mirror_end..].fill(0);
        }
    }
}

/// The surface's layers measured along one row.
struct Rows<'a> {
    shadows: &'a [Shadow],
    surface: &'a [Layer],
    rows: Vec<(Layer, Distance, f32)>,
    light: Vec<f32>,
    cy: f32,
}

impl Rows<'_> {
    fn at(&mut self, y: i32) {
        self.cy = y as f32 + 0.5;
        let cy = self.cy;
        self.rows.clear();
        self.rows.extend(self.surface.iter().map(|l| {
            let (d, qy) = l.shape.row(cy);
            (*l, d, qy)
        }));
    }
    fn span(&mut self, x0: i32, out: &mut [u32]) {
        Chrome::span(self.shadows, &self.rows, self.cy, x0, out, &mut self.light);
    }
}

/// Rows of the panel surface: the columns left of its straight middle, and the middle's colour.
#[derive(Default)]
struct Strip {
    key: Vec<u32>,
    /// The first row, counted from the row the strip is anchored to.
    first: i32,
    columns: usize,
    left: Vec<u32>,
    middle: Vec<u32>,
}

impl Strip {
    /// Holds canvas rows `rows`, counted from row `anchor`, unless it already holds them for `key`.
    fn keep(&mut self, painter: &mut Rows, key: Vec<u32>, rows: std::ops::Range<i32>, anchor: i32, columns: i32) {
        let first = rows.start - anchor;
        if self.key == key && self.first == first && self.middle.len() == rows.len() && self.columns == columns as usize {
            return;
        }
        (self.key, self.first, self.columns) = (key, first, columns as usize);
        self.left.clear();
        self.middle.clear();
        for y in rows {
            painter.at(y);
            let start = self.left.len();
            self.left.resize(start + self.columns, 0);
            painter.span(0, &mut self.left[start..]);
            let mut middle = 0;
            painter.span(columns, std::slice::from_mut(&mut middle));
            self.middle.push(middle);
        }
    }
    /// Row `index` counted from the anchor row.
    fn row(&self, index: i32) -> Option<(&[u32], u32)> {
        let i = usize::try_from(index - self.first).ok().filter(|&i| i < self.middle.len())?;
        Some((&self.left[i * self.columns..][..self.columns], self.middle[i]))
    }
}

/// The panel surface of earlier frames: the rows that follow its top edge and those that follow its bottom edge.
#[derive(Default)]
pub(super) struct Backdrop {
    top: Strip,
    bottom: Strip,
}

/// Direct2D's alpha correction coefficients for a text gamma (DirectWrite's gamma-incorrect target ratios, one row per
/// 0.1 from 1.0 to 2.2), already normalized.
fn gamma_ratios(gamma: f32) -> [f32; 4] {
    const RATIOS: [[f32; 4]; 13] = [
        [0.0000, 0.0000, 0.0000, 0.0000],
        [0.0166, -0.0807, 0.2227, -0.0751],
        [0.0350, -0.1760, 0.4325, -0.1370],
        [0.0543, -0.2821, 0.6302, -0.1876],
        [0.0739, -0.3963, 0.8167, -0.2287],
        [0.0933, -0.5161, 0.9926, -0.2616],
        [0.1121, -0.6395, 1.1588, -0.2877],
        [0.1300, -0.7649, 1.3159, -0.3080],
        [0.1469, -0.8911, 1.4644, -0.3234],
        [0.1627, -1.0170, 1.6051, -0.3347],
        [0.1773, -1.1420, 1.7385, -0.3426],
        [0.1908, -1.2652, 1.8650, -0.3476],
        [0.2031, -1.3864, 1.9851, -0.3501],
    ];
    let row = RATIOS[((gamma.clamp(1.0, 2.2) - 1.0) / 0.1).round() as usize];
    let (norm13, norm24) = (65536.0 / (255.0 * 255.0), 256.0 / 255.0);
    [norm13 * row[0], norm24 * row[1], norm13 * row[2], norm24 * row[3]]
}

/// Coverage-to-alpha table for grayscale text in `color`, as Direct2D blends it.
pub(super) fn text_alpha(color: D2D1_COLOR_F, contrast: f32, gamma: [f32; 4]) -> [u8; 256] {
    let (r, g, b) = (color.r.clamp(0.0, 1.0), color.g.clamp(0.0, 1.0), color.b.clamp(0.0, 1.0));
    // Light text on a dark background gets less contrast enhancement.
    let k = contrast * (3.0 - 4.0 * (0.30 * r + 0.59 * g + 0.11 * b)).clamp(0.0, 1.0);
    let f = 0.25 * r + 0.5 * g + 0.25 * b;
    let mut table = [0; 256];
    for (coverage, alpha) in table.iter_mut().enumerate() {
        let a = coverage as f32 / 255.0;
        let a = a * (k + 1.0) / (a * k + 1.0);
        let a = a + a * (1.0 - a) * ((gamma[0] * f + gamma[1]) * a + (gamma[2] * f + gamma[3]));
        *alpha = byte(a.clamp(0.0, 1.0) * color.a.clamp(0.0, 1.0)) as u8;
    }
    table
}

/// `color` without its opacity, packed.
fn opaque(color: D2D1_COLOR_F) -> u32 {
    let channel = |v: f32| byte(v.clamp(0.0, 1.0));
    0xff00_0000 | channel(color.r) << 16 | channel(color.g) << 8 | channel(color.b)
}

/// Identifies a glyph run drawn at `scale` with its baseline origin at `fraction` inside a pixel, plus `extra`.
unsafe fn run_key(run: &DWRITE_GLYPH_RUN, mode: DWRITE_MEASURING_MODE, scale: f32, fraction: (f32, f32), extra: &[f32]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let count = run.glyphCount as usize;
    (run.fontFace.as_ref().map_or(0, |f| f.as_raw() as usize), run.fontEmSize.to_bits(), run.isSideways.0, run.bidiLevel, mode.0).hash(&mut hasher);
    std::slice::from_raw_parts(run.glyphIndices, count).hash(&mut hasher);
    if !run.glyphAdvances.is_null() {
        std::slice::from_raw_parts(run.glyphAdvances, count).iter().for_each(|a| a.to_bits().hash(&mut hasher));
    }
    if !run.glyphOffsets.is_null() {
        std::slice::from_raw_parts(run.glyphOffsets, count).iter().for_each(|o| (o.advanceOffset.to_bits(), o.ascenderOffset.to_bits()).hash(&mut hasher));
    }
    [scale, fraction.0, fraction.1].iter().chain(extra).for_each(|v| v.to_bits().hash(&mut hasher));
    hasher.finish()
}

/// Keeps at most `limit` results, starting over when full.
fn kept<'a, T>(map: &'a mut HashMap<u64, T>, key: u64, limit: usize, make: impl FnOnce() -> Result<T>) -> Result<&'a T> {
    if !map.contains_key(&key) {
        if map.len() >= limit {
            map.clear();
        }
        map.insert(key, make()?);
    }
    Ok(&map[&key])
}

/// What a text layout is drawn with: passed to DirectWrite as the drawing context.
pub(super) struct Pen<'c, 'p> {
    pub canvas: &'c mut Canvas<'p>,
    pub color: D2D1_COLOR_F,
    /// The colour of text ranges that carry a drawing effect.
    pub effect: D2D1_COLOR_F,
    pub clip: Rect,
    /// Pixels per DIP and the pixel position of the layout space's origin.
    pub scale: f32,
    pub origin: (f32, f32),
}

/// A colour glyph run drawn by Direct2D, relative to the pixel its baseline origin falls in, and its font face.
struct Sprite {
    left: i32,
    top: i32,
    width: i32,
    pixels: Vec<u32>,
    _face: Option<IDWriteFontFace>,
}

/// Colour glyphs (emoji) drawn by Direct2D, which knows every colour font format (COLR v1 gradients, SVG, bitmaps),
/// into a small bitmap. Each result is kept, so the same emoji in later frames is a copy.
struct ColorGlyphs {
    target: ID2D1DCRenderTarget,
    context: ID2D1DeviceContext7,
    brush: ID2D1SolidColorBrush,
    bitmap: super::Buffer,
    sprites: HashMap<u64, Sprite>,
}

impl ColorGlyphs {
    /// `None` before Windows 11, whose emoji font has only the flat colour layers DirectWrite can split up itself.
    unsafe fn new() -> Result<Option<Self>> {
        let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let target = factory.CreateDCRenderTarget(&D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            ..Default::default()
        })?;
        let Ok(context) = target.cast::<ID2D1DeviceContext7>() else { return Ok(None) };
        context.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        let brush = target.CreateSolidColorBrush(&D2D1_COLOR_F::default(), None)?;
        Ok(Some(Self { target, context, brush, bitmap: super::Buffer::new(64, 64)?, sprites: HashMap::new() }))
    }

    /// The run with its baseline origin at `(fx, fy)` inside pixel (0, 0).
    #[allow(clippy::too_many_arguments)]
    unsafe fn sprite(
        &mut self,
        run: &DWRITE_GLYPH_RUN,
        description: *const DWRITE_GLYPH_RUN_DESCRIPTION,
        mode: DWRITE_MEASURING_MODE,
        origin: (f32, f32),
        scale: f32,
        (fx, fy): (f32, f32),
        color: D2D1_COLOR_F,
    ) -> Result<(u64, &Sprite)> {
        let key = run_key(run, mode, scale, (fx, fy), &[color.r, color.g, color.b, color.a]);
        let mut sprites = std::mem::take(&mut self.sprites);
        let made = kept(&mut sprites, key, 128, || self.draw(run, description, mode, origin, scale, (fx, fy), color)).map(|_| ());
        self.sprites = sprites;
        made?;
        Ok((key, &self.sprites[&key]))
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw(
        &mut self,
        run: &DWRITE_GLYPH_RUN,
        description: *const DWRITE_GLYPH_RUN_DESCRIPTION,
        mode: DWRITE_MEASURING_MODE,
        (x, y): (f32, f32),
        scale: f32,
        (fx, fy): (f32, f32),
        color: D2D1_COLOR_F,
    ) -> Result<Sprite> {
        let place = |dx: f32, dy: f32| Matrix3x2 { M11: scale, M12: 0.0, M21: 0.0, M22: scale, M31: fx - x * scale + dx, M32: fy - y * scale + dy };
        let bind = |bitmap: &super::Buffer| self.target.BindDC(bitmap.dc, &RECT { left: 0, top: 0, right: bitmap.width, bottom: bitmap.height });
        bind(&self.bitmap)?;
        self.context.SetDpi(96.0, 96.0);
        self.context.SetTransform(&place(0.0, 0.0));
        let bounds = self.context.GetGlyphRunWorldBounds(Vector2 { X: x, Y: y }, run, mode)?;
        let (left, top) = (bounds.left.floor() as i32 - 1, bounds.top.floor() as i32 - 1);
        let (width, height) = (bounds.right.ceil() as i32 + 1 - left, bounds.bottom.ceil() as i32 + 1 - top);
        if width <= 0 || height <= 0 {
            return Ok(Sprite { left: 0, top: 0, width: 0, pixels: Vec::new(), _face: None });
        }
        if width > self.bitmap.width || height > self.bitmap.height {
            self.bitmap = super::Buffer::new(width.max(self.bitmap.width), height.max(self.bitmap.height))?;
            bind(&self.bitmap)?;
        }
        self.context.SetTransform(&place(-left as f32, -top as f32));
        self.brush.SetColor(&color);
        self.context.BeginDraw();
        self.context.Clear(Some(&D2D1_COLOR_F::default()));
        self.context.DrawGlyphRunWithColorSupport(
            Vector2 { X: x, Y: y }, run, Some(description), &self.brush, None, 0, mode, D2D1_COLOR_BITMAP_GLYPH_SNAP_OPTION_DEFAULT,
        );
        self.context.EndDraw(None, None)?;
        let source = self.bitmap.pixels();
        let stride = self.bitmap.width as usize;
        let pixels = (0..height as usize).flat_map(|row| source[row * stride..row * stride + width as usize].iter().copied()).collect();
        Ok(Sprite { left, top, width, pixels, _face: (*run.fontFace).clone() })
    }
}

/// A glyph run's grayscale coverage, relative to the pixel its baseline origin falls in. Holding the font face keeps
/// its address, part of the key, from being reused.
struct Mask {
    left: i32,
    top: i32,
    width: i32,
    coverage: Vec<u8>,
    _face: Option<IDWriteFontFace>,
}

/// What drawing a layout put on the canvas, relative to the pixel its origin falls in, so a later frame repeats it
/// without DirectWrite.
enum Mark {
    /// A rasterized run whose baseline origin falls in the pixel `(x, y)` from the layout's.
    Glyphs { mask: u64, x: i32, y: i32, color: D2D1_COLOR_F },
    Sprite { sprite: u64, x: i32, y: i32 },
    Line { left: f32, top: f32, right: f32, bottom: f32, color: D2D1_COLOR_F },
}

/// A layout drawn at one scale and colour, its origin at one spot inside a pixel; holding the layout keeps its address
/// from being reused.
struct Record {
    _layout: IDWriteTextLayout,
    marks: Vec<Mark>,
}

/// Draws text layouts into a `Pen`'s canvas.
#[implement(IDWriteTextRenderer)]
pub(super) struct Text {
    factory: IDWriteFactory3,
    params: IDWriteRenderingParams,
    contrast: f32,
    gamma: [f32; 4],
    /// Created the first time a colour glyph shows up; `None` inside when Direct2D cannot draw colour glyph runs.
    color: RefCell<Option<Option<ColorGlyphs>>>,
    /// Rasterized runs, so a frame that redraws the same words only blends them.
    masks: RefCell<HashMap<u64, Mask>>,
    /// The premultiplied pixel for each coverage value, by colour.
    tints: RefCell<Vec<([u32; 4], Box<[u32; 256]>)>>,
    /// Layouts drawn since they were last changed, and the marks of the one being drawn with the pixel its origin
    /// falls in.
    records: RefCell<HashMap<(usize, [u32; 11]), Record>>,
    recording: RefCell<Option<((i32, i32), Vec<Mark>)>>,
}

impl Text {
    pub fn new(factory: &IDWriteFactory) -> Result<ComObject<Self>> {
        unsafe {
            let factory: IDWriteFactory3 = factory.cast()?;
            let params = factory.CreateRenderingParams()?;
            let contrast = params.cast::<IDWriteRenderingParams1>().map_or(1.0, |p| p.GetGrayscaleEnhancedContrast());
            let gamma = gamma_ratios(params.GetGamma());
            Ok(ComObject::new(Self {
                factory,
                params,
                contrast,
                gamma,
                color: RefCell::new(None),
                masks: Default::default(),
                tints: Default::default(),
                records: Default::default(),
                recording: Default::default(),
            }))
        }
    }

    /// Draws `layout` with its top-left at `(x, y)` in layout DIPs, repeating what an earlier frame drew for the same
    /// layout, scale and colours: a layout whose origin lies as far into a pixel lands the same, whole pixels away.
    pub fn draw(text: &ComObject<Self>, layout: &IDWriteTextLayout, pen: &mut Pen, x: f32, y: f32) -> Result<()> {
        let (px, py) = (pen.origin.0 + x * pen.scale, pen.origin.1 + y * pen.scale);
        let at = (px.floor() as i32, py.floor() as i32);
        let mut key = [0; 11];
        let colors = [pen.color, pen.effect].into_iter().flat_map(|c| [c.r, c.g, c.b, c.a]);
        let values = [px - px.floor(), py - py.floor(), pen.scale].into_iter().chain(colors);
        key.iter_mut().zip(values).for_each(|(k, v)| *k = v.to_bits());
        let key = (layout.as_raw() as usize, key);
        if text.records.borrow().get(&key).is_some_and(|record| text.replay(&record.marks, pen, at)) {
            return Ok(());
        }
        *text.recording.borrow_mut() = Some((at, Vec::new()));
        let drawn = unsafe { layout.Draw(Some((pen as *mut Pen).cast()), &*text.as_interface::<IDWriteTextRenderer>(), x, y) };
        let marks = text.recording.borrow_mut().take().map(|(_, marks)| marks).unwrap_or_default();
        drawn?;
        let mut records = text.records.borrow_mut();
        if records.len() >= 256 {
            records.clear();
        }
        records.insert(key, Record { _layout: layout.clone(), marks });
        Ok(())
    }

    /// Drops what earlier frames drew.
    pub fn forget(&self) {
        self.records.borrow_mut().clear();
    }

    /// Drops what earlier frames drew of `layout`, before it changes or goes.
    pub fn forget_layout(&self, layout: &IDWriteTextLayout) {
        let address = layout.as_raw() as usize;
        self.records.borrow_mut().retain(|key, _| key.0 != address);
    }

    /// Blends `marks` relative to pixel `at` when every glyph they need is still kept.
    fn replay(&self, marks: &[Mark], pen: &mut Pen, (ax, ay): (i32, i32)) -> bool {
        let masks = self.masks.borrow();
        let color = self.color.borrow();
        let sprites = color.as_ref().and_then(|c| c.as_ref()).map(|c| &c.sprites);
        let ready = marks.iter().all(|mark| match mark {
            Mark::Glyphs { mask, .. } => masks.contains_key(mask),
            Mark::Sprite { sprite, .. } => sprites.is_some_and(|s| s.contains_key(sprite)),
            Mark::Line { .. } => true,
        });
        if !ready {
            return false;
        }
        for mark in marks {
            match *mark {
                Mark::Glyphs { mask, x, y, color } => self.blend(pen, &masks[&mask], ax + x, ay + y, color),
                Mark::Sprite { sprite, x, y } => {
                    let sprite = &sprites.unwrap()[&sprite];
                    pen.canvas.sprite(pen.clip, ax + x + sprite.left, ay + y + sprite.top, sprite.width, &sprite.pixels);
                }
                Mark::Line { left, top, right, bottom, color } => {
                    let (ax, ay) = (ax as f32, ay as f32);
                    pen.canvas.rectangle(pen.clip, ax + left, ay + top, ax + right, ay + bottom, Ink::new(color));
                }
            }
        }
        true
    }

    /// Records what was just drawn at pixel `(x, y)`, relative to the pixel the layout's origin falls in.
    fn mark(&self, make: impl FnOnce(i32, i32) -> Mark, (x, y): (i32, i32)) {
        if let Some(((ax, ay), marks)) = self.recording.borrow_mut().as_mut() {
            marks.push(make(x - *ax, y - *ay));
        }
    }

    fn blend(&self, pen: &mut Pen, mask: &Mask, x: i32, y: i32, color: D2D1_COLOR_F) {
        if mask.width == 0 {
            return;
        }
        let key = [color.r, color.g, color.b, color.a].map(f32::to_bits);
        let mut tints = self.tints.borrow_mut();
        let index = match tints.iter().position(|(k, _)| *k == key) {
            Some(index) => index,
            None => {
                if tints.len() >= 16 {
                    tints.clear();
                }
                let (alpha, rgb) = (text_alpha(color, self.contrast, self.gamma), opaque(color));
                tints.push((key, Box::new(alpha.map(|a| scale(rgb, a as u32)))));
                tints.len() - 1
            }
        };
        pen.canvas.mask(pen.clip, x + mask.left, y + mask.top, mask.width, &mask.coverage, &tints[index].1);
    }

    unsafe fn glyphs(&self, pen: &mut Pen, x: f32, y: f32, mode: DWRITE_MEASURING_MODE, run: &DWRITE_GLYPH_RUN, color: D2D1_COLOR_F) -> Result<()> {
        let (bx, by) = (pen.origin.0 + x * pen.scale, pen.origin.1 + y * pen.scale);
        let fraction = (bx - bx.floor(), by - by.floor());
        let key = run_key(run, mode, pen.scale, fraction, &[]);
        let mut masks = self.masks.borrow_mut();
        let mask = kept(&mut masks, key, 256, || self.rasterize(x, y, mode, run, pen.scale, fraction))?;
        let (px, py) = (bx.floor() as i32, by.floor() as i32);
        self.blend(pen, mask, px, py, color);
        self.mark(|x, y| Mark::Glyphs { mask: key, x, y, color }, (px, py));
        Ok(())
    }

    /// The run's coverage with its baseline origin at `(fx, fy)` inside pixel (0, 0).
    unsafe fn rasterize(&self, x: f32, y: f32, mode: DWRITE_MEASURING_MODE, run: &DWRITE_GLYPH_RUN, scale: f32, (fx, fy): (f32, f32)) -> Result<Mask> {
        let transform = DWRITE_MATRIX { m11: scale, m12: 0.0, m21: 0.0, m22: scale, dx: fx - x * scale, dy: fy - y * scale };
        let face: IDWriteFontFace3 = run.fontFace.as_ref().ok_or_else(|| Error::from(E_POINTER))?.cast()?;
        let (mut rendering, mut grid) = (DWRITE_RENDERING_MODE1_DEFAULT, DWRITE_GRID_FIT_MODE_DEFAULT);
        face.GetRecommendedRenderingMode(
            run.fontEmSize, 96.0, 96.0, Some(&transform), run.isSideways.as_bool(), DWRITE_OUTLINE_THRESHOLD_ANTIALIASED,
            mode, &self.params, &mut rendering, &mut grid,
        )?;
        // Direct2D draws outlines of large glyphs as geometry, the same smooth edge as symmetric anti-aliasing, and
        // downsamples symmetric text from 200% scale up.
        if rendering == DWRITE_RENDERING_MODE1_OUTLINE {
            rendering = DWRITE_RENDERING_MODE1_NATURAL_SYMMETRIC;
        }
        if rendering == DWRITE_RENDERING_MODE1_NATURAL_SYMMETRIC && scale >= 2.0 {
            rendering = DWRITE_RENDERING_MODE1_NATURAL_SYMMETRIC_DOWNSAMPLED;
        }
        let analysis = self.factory.CreateGlyphRunAnalysis(
            run, Some(&transform), rendering, mode, grid, DWRITE_TEXT_ANTIALIAS_MODE_GRAYSCALE, x, y,
        )?;
        let bounds = analysis.GetAlphaTextureBounds(DWRITE_TEXTURE_ALIASED_1x1)?;
        let (width, height) = (bounds.right - bounds.left, bounds.bottom - bounds.top);
        if width <= 0 || height <= 0 {
            return Ok(Mask { left: 0, top: 0, width: 0, coverage: Vec::new(), _face: None });
        }
        let mut coverage = vec![0u8; (width * height) as usize];
        analysis.CreateAlphaTexture(DWRITE_TEXTURE_ALIASED_1x1, &bounds, &mut coverage)?;
        Ok(Mask { left: bounds.left, top: bounds.top, width, coverage, _face: (*run.fontFace).clone() })
    }
}

impl IDWritePixelSnapping_Impl for Text_Impl {
    fn IsPixelSnappingDisabled(&self, _: *const core::ffi::c_void) -> Result<BOOL> {
        Ok(false.into())
    }
    fn GetCurrentTransform(&self, context: *const core::ffi::c_void, transform: *mut DWRITE_MATRIX) -> Result<()> {
        let pen = unsafe { &*(context as *const Pen) };
        unsafe {
            *transform = DWRITE_MATRIX { m11: 1.0, m12: 0.0, m21: 0.0, m22: 1.0, dx: pen.origin.0 / pen.scale, dy: pen.origin.1 / pen.scale };
        }
        Ok(())
    }
    fn GetPixelsPerDip(&self, context: *const core::ffi::c_void) -> Result<f32> {
        Ok(unsafe { &*(context as *const Pen) }.scale)
    }
}

impl IDWriteTextRenderer_Impl for Text_Impl {
    fn DrawGlyphRun(
        &self,
        context: *const core::ffi::c_void,
        x: f32,
        y: f32,
        mode: DWRITE_MEASURING_MODE,
        run: *const DWRITE_GLYPH_RUN,
        description: *const DWRITE_GLYPH_RUN_DESCRIPTION,
        effect: Ref<IUnknown>,
    ) -> Result<()> {
        unsafe {
            let pen = &mut *(context as *mut Pen);
            let color = if effect.is_some() { pen.effect } else { pen.color };
            let colorful = (*run).fontFace.as_ref().and_then(|f| f.cast::<IDWriteFontFace2>().ok()).is_some_and(|f| f.IsColorFont().as_bool());
            if !colorful {
                return self.glyphs(pen, x, y, mode, &*run, color);
            }
            let transform = DWRITE_MATRIX { m11: pen.scale, m12: 0.0, m21: 0.0, m22: pen.scale, dx: pen.origin.0, dy: pen.origin.1 };
            let layers = match self.factory.TranslateColorGlyphRun(x, y, run, Some(description), mode, Some(&transform), 0) {
                Ok(layers) => layers,
                Err(e) if e.code() == DWRITE_E_NOCOLOR => return self.glyphs(pen, x, y, mode, &*run, color),
                Err(e) => return Err(e),
            };
            let mut slot = self.color.borrow_mut();
            if let Some(glyphs) = slot.get_or_insert_with(|| ColorGlyphs::new().ok().flatten()) {
                let (bx, by) = (pen.origin.0 + x * pen.scale, pen.origin.1 + y * pen.scale);
                let (key, sprite) = glyphs.sprite(&*run, description, mode, (x, y), pen.scale, (bx - bx.floor(), by - by.floor()), color)?;
                let (px, py) = (bx.floor() as i32, by.floor() as i32);
                pen.canvas.sprite(pen.clip, px + sprite.left, py + sprite.top, sprite.width, &sprite.pixels);
                self.mark(|x, y| Mark::Sprite { sprite: key, x, y }, (px, py));
                return Ok(());
            }
            // Flat colour layers, each in its own colour (Direct2D ignores the text's opacity for them) or the text's.
            while layers.MoveNext()?.as_bool() {
                let layer = &*layers.GetCurrentRun()?;
                let ink = if layer.paletteIndex == 0xffff {
                    color
                } else {
                    let c = layer.runColor;
                    D2D1_COLOR_F { r: c.r, g: c.g, b: c.b, a: c.a }
                };
                self.glyphs(pen, layer.baselineOriginX, layer.baselineOriginY, mode, &layer.glyphRun, ink)?;
            }
            Ok(())
        }
    }
    fn DrawUnderline(
        &self,
        context: *const core::ffi::c_void,
        x: f32,
        y: f32,
        underline: *const DWRITE_UNDERLINE,
        effect: Ref<IUnknown>,
    ) -> Result<()> {
        unsafe {
            let pen = &mut *(context as *mut Pen);
            let u = &*underline;
            let color = if effect.is_some() { pen.effect } else { pen.color };
            let (s, (ox, oy)) = (pen.scale, pen.origin);
            let top = y + u.offset;
            let (left, top, right, bottom) = (ox + x * s, oy + top * s, ox + (x + u.width) * s, oy + (top + u.thickness) * s);
            pen.canvas.rectangle(pen.clip, left, top, right, bottom, Ink::new(color));
            self.mark(|x, y| {
                let (x, y) = (x as f32, y as f32);
                Mark::Line { left: left + x, top: top + y, right: right + x, bottom: bottom + y, color }
            }, (0, 0));
            Ok(())
        }
    }
    fn DrawStrikethrough(&self, _: *const core::ffi::c_void, _: f32, _: f32, _: *const DWRITE_STRIKETHROUGH, _: Ref<IUnknown>) -> Result<()> {
        Ok(())
    }
    fn DrawInlineObject(
        &self,
        context: *const core::ffi::c_void,
        x: f32,
        y: f32,
        object: Ref<IDWriteInlineObject>,
        sideways: BOOL,
        right_to_left: BOOL,
        effect: Ref<IUnknown>,
    ) -> Result<()> {
        // The trimming ellipsis draws itself back through this renderer.
        let renderer = self.as_interface::<IDWriteTextRenderer>();
        unsafe { object.ok()?.Draw(Some(context), &*renderer, x, y, sideways.as_bool(), right_to_left.as_bool(), effect.as_ref()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coverage_follows_the_outline() {
        let shape = Shape { left: 10.0, top: 10.0, right: 50.0, bottom: 30.0, radius: 6.0 };
        assert_eq!(fill(shape.distance(30.5, 20.5)), 1.0, "inside");
        assert_eq!(fill(shape.distance(5.5, 20.5)), 0.0, "outside");
        assert!((fill(shape.distance(10.0, 20.5)) - 0.5).abs() < 1e-6, "a pixel centred on the left edge is half covered");
        assert_eq!(fill(shape.distance(10.5, 10.5)), 0.0, "the rounded corner leaves the square corner empty");
        assert!((stroke(0.0, 0.5) - 0.5).abs() < 1e-6, "a half-pixel hairline covers half a pixel");
        assert!((stroke(0.0, 2.0) - 1.0).abs() < 1e-6);
        let clamped = Shape { left: 0.0, top: 0.0, right: 40.0, bottom: 10.0, radius: 50.0 };
        assert!(clamped.distance(20.0, 0.0).abs() < 1e-4, "the radius is clamped to half the height");
    }

    #[test]
    fn fill_matches_the_distance_to_the_outline() {
        let (width, height) = (64usize, 40usize);
        let backdrop = 0x8020_4060u32;
        let inks = [D2D1_COLOR_F { r: 0.36, g: 0.55, b: 0.94, a: 1.0 }, D2D1_COLOR_F { r: 1.0, g: 0.5, b: 0.0, a: 0.3 }];
        let shapes = [
            Shape { left: 4.3, top: 3.7, right: 58.6, bottom: 30.2, radius: 8.6 },
            Shape { left: 10.0, top: 10.0, right: 30.0, bottom: 20.0, radius: 50.0 },
            Shape { left: 2.5, top: 2.5, right: 40.25, bottom: 37.5, radius: 0.3 },
        ];
        for ink in inks {
            for shape in shapes {
                let clip = Rect { left: 0, top: 5, right: 50, bottom: height as i32 };
                let mut pixels = vec![backdrop; width * height];
                Canvas::new(&mut pixels, width, width as i32, height as i32).fill(clip, shape, Ink::new(ink));
                for y in 0..height {
                    for x in 0..width {
                        let inside = (clip.left..clip.right).contains(&(x as i32)) && (clip.top..clip.bottom).contains(&(y as i32));
                        let cover = if inside { byte(fill(shape.distance(x as f32 + 0.5, y as f32 + 0.5))) } else { 0 };
                        let want = if cover == 0 { backdrop } else { blend(backdrop, scale(Ink::new(ink).packed(), cover)) };
                        let (got, want) = (pixels[y * width + x].to_le_bytes(), want.to_le_bytes());
                        assert!(got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 1), "{shape:?} {x},{y}: {got:?} != {want:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_entrance_shrinks_the_frame_toward_its_anchor() {
        let (width, height) = (40, 30);
        // An opaque block from (10, 8) to (30, 20).
        let source: Vec<u32> = (0..width * height)
            .map(|i| if (10..30).contains(&(i % width)) && (8..20).contains(&(i / width)) { 0xff40_80c0 } else { 0 })
            .collect();
        let mut pixels = vec![0xdead_beef; (width * height) as usize];
        Canvas::new(&mut pixels, width as usize, width, height).scaled(&source, width, height, (20.0, 8.0), 1.0);
        assert!(pixels == source, "at full size the frame is copied as it is");
        Canvas::new(&mut pixels, width as usize, width, height).scaled(&source, width, height, (20.0, 8.0), 0.5);
        let at = |x: usize, y: usize| pixels[y * width as usize + x];
        // Half size toward the top middle: the block spans (15, 8) to (25, 14).
        assert_eq!(at(20, 10), 0xff40_80c0, "inside stays opaque");
        assert_eq!(at(20, 8), 0xff40_80c0, "the anchored edge stays put");
        assert_eq!(at(12, 10), 0, "left of the shrunk block is transparent");
        assert_eq!(at(20, 16), 0, "below the shrunk block is transparent");
        assert_eq!((at(14, 10), at(15, 10)), (0, 0xff40_80c0), "the shrunk block starts at 15");
        // Slightly shrunk, the left edge moves to 10.4 and covers most of pixel 10.
        Canvas::new(&mut pixels, width as usize, width, height).scaled(&source, width, height, (20.0, 8.0), 0.96);
        let edge = pixels[10 * width as usize + 10];
        assert!((150..=158).contains(&(edge >> 24)), "the edge is filtered: {edge:#x}");
        // Pixel by pixel, the same filter is down the column and then across, each channel rounded down.
        let (width, height) = (37, 23);
        let mut seed = 0x2545_f491u32;
        let source: Vec<u32> = (0..width * height).map(|_| { seed ^= seed << 13; seed ^= seed >> 17; seed ^= seed << 5; seed }).collect();
        let at = |x: i32, y: i32| if (0..width).contains(&x) && (0..height).contains(&y) { source[(y * width + x) as usize] } else { 0 };
        let lerp = |a: u32, b: u32, f: u32| (0..4).map(|c| ((((a >> (8 * c)) & 255) * (256 - f) + ((b >> (8 * c)) & 255) * f) >> 8) << (8 * c)).sum::<u32>();
        for (anchor, scale) in [((18.5, 0.0), 0.96), ((5.0, 23.0), 0.9), ((0.0, 0.0), 0.97), ((30.0, 11.0), 0.5), ((18.5, 23.0), 1.0)] {
            let place = |q: i32, anchor: f32| {
                let p = ((anchor + (q as f32 + 0.5 - anchor) / scale - 0.5) * 256.0).round() as i32;
                (p >> 8, (p & 255) as u32)
            };
            let mut pixels = vec![0xdead_beef; (width * height) as usize];
            Canvas::new(&mut pixels, width as usize, width, height).scaled(&source, width, height, anchor, scale);
            for (y, x) in (0..height).flat_map(|y| (0..width).map(move |x| (y, x))) {
                let ((sx, fx), (sy, fy)) = (place(x, anchor.0), place(y, anchor.1));
                let expected = if (-1..width).contains(&sx) {
                    lerp(lerp(at(sx, sy), at(sx, sy + 1), fy), lerp(at(sx + 1, sy), at(sx + 1, sy + 1), fy), fx)
                } else {
                    0
                };
                assert_eq!(pixels[(y * width + x) as usize], expected, "({x}, {y}) toward {anchor:?} at {scale}");
            }
        }
    }

    #[test]
    fn text_alpha_matches_direct2d() {
        // Direct2D's grayscale alpha for coverage 32/255 and 128/255 at gamma 1.8 and contrast 1, measured from its
        // software renderer.
        let gamma = gamma_ratios(1.8);
        let gray = |v: f32| D2D1_COLOR_F { r: v, g: v, b: v, a: 1.0 };
        for (color, low, mid) in [(gray(0.0), 34.0, 118.0), (gray(128.0 / 255.0), 67.0, 162.0), (gray(1.0), 61.0, 177.0)] {
            let table = text_alpha(color, 1.0, gamma);
            assert!((table[32] as f32 - low).abs() <= 1.0, "{color:?}: {}", table[32]);
            assert!((table[128] as f32 - mid).abs() <= 1.0, "{color:?}: {}", table[128]);
        }
        assert_eq!(text_alpha(gray(0.0), 1.0, gamma)[255], 255);
        assert_eq!(text_alpha(gray(0.0), 1.0, gamma)[0], 0);
    }

    /// Text drawn by this renderer and by Direct2D's software renderer, pixel by pixel: Chinese, Latin, Zhuyin, a
    /// trimming ellipsis and an emoji, dark and light, in several sizes and scales.
    #[test]
    fn text_matches_direct2d() { unsafe {
        use windows::Win32::{Graphics::Gdi::*, System::Com::*};
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let factory: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).unwrap();
        let renderer = Text::new(&factory).unwrap();
        let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).unwrap();
        let target = d2d.CreateDCRenderTarget(&D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            ..Default::default()
        }).unwrap();
        let (width, height) = (720, 160);
        let reference = super::super::Buffer::new(width, height).unwrap();
        let text: Vec<u16> = "候選視窗abc123ㄋㄧˇ😀".encode_utf16().collect();
        let family = crate::font::family();
        for (size, scale) in [(18.0, 1.0), (16.0, 1.5), (14.0, 1.25), (18.0, 2.0)] {
            let format = factory.CreateTextFormat(&family, None, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("zh-TW")).unwrap();
            let layout = factory.CreateTextLayout(&text, &format, 10000.0, 1000.0).unwrap();
            for color in [D2D1_COLOR_F { r: 0.08, g: 0.08, b: 0.09, a: 0.92 }, D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.94 }, D2D1_COLOR_F { r: 0.36, g: 0.55, b: 0.94, a: 0.6 }] {
                target.BindDC(reference.dc, &RECT { left: 0, top: 0, right: width, bottom: height }).unwrap();
                target.SetDpi(96.0 * scale, 96.0 * scale);
                target.BeginDraw();
                target.Clear(Some(&D2D1_COLOR_F::default()));
                let brush = target.CreateSolidColorBrush(&color, None).unwrap();
                target.DrawTextLayout(Vector2 { X: 3.0, Y: 2.5 }, &layout, &brush, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
                target.EndDraw(None, None).unwrap();
                let _ = GdiFlush();
                let mut mine = vec![0u32; (width * height) as usize];
                let mut canvas = Canvas::new(&mut mine, width as usize, width, height);
                let clip = canvas.bounds();
                let mut pen = Pen { canvas: &mut canvas, color, effect: color, clip, scale, origin: (0.0, 0.0) };
                Text::draw(&renderer, &layout, &mut pen, 3.0, 2.5).unwrap();
                // A second frame repeats the first one's marks.
                let mut again = vec![0u32; (width * height) as usize];
                let mut canvas = Canvas::new(&mut again, width as usize, width, height);
                let mut pen = Pen { canvas: &mut canvas, color, effect: color, clip, scale, origin: (0.0, 0.0) };
                Text::draw(&renderer, &layout, &mut pen, 3.0, 2.5).unwrap();
                assert!(again == mine, "the repeated frame is the same");
                let (mut total, mut inked) = (0u64, 0u64);
                for (a, b) in mine.iter().zip(reference.pixels()) {
                    if (a | b) >> 24 != 0 {
                        inked += 1;
                        total += a.to_le_bytes().iter().zip(b.to_le_bytes()).map(|(x, y)| x.abs_diff(y) as u64).sum::<u64>();
                    }
                }
                let mean = total as f64 / (inked.max(1) * 4) as f64;
                assert!(inked > 500, "something was drawn at {size}/{scale}");
                // Same rasterizer and blend: what is left is subpixel glyph placement at high scale.
                let limit = if scale >= 2.0 { 2.5 } else { 1.0 };
                assert!(mean <= limit, "{size}pt at {scale}x {color:?}: mean channel difference {mean:.2} over {inked} pixels");
            }
        }
    }}

    /// The panel surface composited layer by layer, pixel by pixel.
    fn reference(chrome: &Chrome, width: usize, height: usize) -> Vec<u32> {
        let (shadows, surface) = (chrome.shadows(), chrome.surface());
        let mut pixels = vec![0; width * height];
        for y in 0..height {
            for x in 0..width {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let mut c = [0.0f32; 4];
                for shadow in &shadows {
                    c = over(c, Ink::new(D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: shadow.alpha }), fill(shadow.shape.distance(px, py)));
                }
                for layer in &surface {
                    if py >= layer.below {
                        continue;
                    }
                    let d = layer.shape.distance(px, py);
                    let cover = match layer.paint {
                        Paint::Fill => fill(d),
                        Paint::Stroke(w) => stroke(d, w),
                    };
                    c = over(c, layer.ink, cover);
                }
                pixels[y * width + x] = pack(c);
            }
        }
        pixels
    }

    #[test]
    fn the_chrome_repeats_straight_rows_and_columns() {
        let (stride, rows) = (300, 170);
        let chrome = |left: f32, top: f32, right: f32, bottom: f32| Chrome {
            panel: Shape { left, top, right, bottom, radius: 21.0 },
            scale: 1.5,
            shadow: 0.42,
            background: D2D1_COLOR_F { r: 0.11, g: 0.11, b: 0.125, a: 0.97 },
            border: D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.08 },
            edge: D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.12 },
        };
        let mut kept = Backdrop::default();
        // One backdrop through a mirrored panel, the same panel wider and taller (reusing its rows), on a canvas wider
        // than the panel's window, a panel too short for a straight band, one off the pixel grid, and the first again.
        for (left, top, right, bottom, width, height) in [
            (24.0, 18.0, 176.0, 87.0, 200, 120),
            (24.0, 18.0, 216.0, 87.0, 240, 120),
            (24.0, 18.0, 216.0, 131.0, 240, 165),
            (24.0, 18.0, 176.0, 87.0, 260, 140),
            (24.0, 18.0, 176.0, 44.0, 200, 80),
            (24.3, 18.0, 175.6, 87.0, 200, 120),
            (24.0, 18.0, 176.0, 87.0, 200, 120),
        ] {
            let chrome = chrome(left, top, right, bottom);
            let mut pixels = vec![0xdead_beef_u32; stride * rows];
            chrome.draw(&mut Canvas::new(&mut pixels, stride, width as i32, height as i32), &mut kept);
            let want = reference(&chrome, width, height);
            // Every pixel matches the layers composited one by one, within rounding.
            for y in 0..height {
                for x in 0..width {
                    let (got, want) = (pixels[y * stride + x].to_le_bytes(), want[y * width + x].to_le_bytes());
                    assert!(got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 1), "{right}x{bottom} in {width}x{height}: pixel {x},{y}: {got:?} != {want:?}");
                }
                assert_eq!(pixels[y * stride + width], 0xdead_beef, "the row ends at the canvas width");
            }
            assert_eq!(pixels[height * stride], 0xdead_beef, "the canvas ends at its height");
            assert_eq!(pixels[0], 0, "the corner outside the shadow is transparent");
        }
    }
}
