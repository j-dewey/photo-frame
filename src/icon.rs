//! The mode and strategy icons: shown for a moment in the middle of the
//! screen, on a semi-transparent squircle with the name under it, when the
//! mode or strategy button is pressed.
//!
//! The PNGs in icons/ are built into the binary, so nothing needs to be on
//! the stick or the SD card. Any size or colour type works; they are drawn
//! with crisp (nearest-neighbour) scaling, which suits pixel art.

use crate::common::{Mode, Strategy};
use crate::presenter::{compose, glyph};
use crate::Res;

/// The squircle's side, as a share of the screen's height.
const SIZE: f32 = 0.28;
/// The icon's side, as a share of the squircle's (at most: it shrinks if
/// the name below needs the room).
const ICON_SHARE: f32 = 0.62;
/// Space above the icon and below the name, as a share of the squircle.
const PAD_SHARE: f32 = 0.12;
/// The longest mode or strategy name fills at most this share of the
/// squircle's width. All names are drawn the same size.
const LABEL_SHARE: f32 = 0.84;
/// Colour of the name: the same near-black as the icons.
const LABEL: [u8; 3] = [20, 20, 20];
/// Squircle colour and opacity (0-1). Light, because the icons are black.
const BACKDROP: [u8; 3] = [245, 245, 245];
const BACKDROP_ALPHA: f32 = 0.72;
/// How square the squircle is: 2 is a circle, higher is squarer. 5 is close
/// to an app icon.
const ROUNDNESS: f32 = 5.0;

/// A decoded RGBA image.
pub struct Icon {
    w: usize,
    h: usize,
    rgba: Vec<u8>,
}

/// One icon per mode and per strategy, decoded once at start-up.
pub struct Icons {
    all: Icon,
    spring: Icon,
    summer: Icon,
    autumn: Icon,
    winter: Icon,
    favorites: Icon,
    random: Icon,
    chronological: Icon,
    jump: Icon,
}

impl Icons {
    pub fn load() -> Res<Icons> {
        Ok(Icons {
            all: decode(include_bytes!("../icons/default.png"))?,
            spring: decode(include_bytes!("../icons/spring.png"))?,
            summer: decode(include_bytes!("../icons/summer.png"))?,
            autumn: decode(include_bytes!("../icons/autumn.png"))?,
            winter: decode(include_bytes!("../icons/winter.png"))?,
            favorites: decode(include_bytes!("../icons/favorites.png"))?,
            random: decode(include_bytes!("../icons/random.png"))?,
            chronological: decode(include_bytes!("../icons/chronological.png"))?,
            jump: decode(include_bytes!("../icons/jump.png"))?,
        })
    }

    pub fn strategy(&self, strategy: Strategy) -> &Icon {
        match strategy {
            Strategy::Random => &self.random,
            Strategy::Chronological => &self.chronological,
            Strategy::Jump => &self.jump,
        }
    }

    pub fn mode(&self, mode: Mode) -> &Icon {
        match mode {
            Mode::All => &self.all,
            Mode::Spring => &self.spring,
            Mode::Summer => &self.summer,
            Mode::Autumn => &self.autumn,
            Mode::Winter => &self.winter,
            Mode::Favorites => &self.favorites,
        }
    }
}

/// Decode a PNG of any colour type into 8-bit RGBA.
fn decode(bytes: &[u8]) -> Res<Icon> {
    use png::{BitDepth, ColorType, Transformations};
    let mut decoder = png::Decoder::new(bytes);
    // Palette -> RGB(A), low bit depths -> 8 bits, 16 bits -> 8 bits.
    decoder.set_transformations(Transformations::EXPAND | Transformations::STRIP_16);
    let mut reader = decoder.read_info()?;
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf)?;
    if info.bit_depth != BitDepth::Eight {
        return Err("unsupported PNG bit depth".into());
    }
    let (w, h) = (info.width as usize, info.height as usize);
    let px = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        ColorType::Rgba => px.to_vec(),
        ColorType::Rgb => px.chunks(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        ColorType::GrayscaleAlpha => px.chunks(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
        ColorType::Grayscale => px.iter().flat_map(|&v| [v, v, v, 255]).collect(),
        ColorType::Indexed => return Err("PNG palette was not expanded".into()),
    };
    Ok(Icon { w, h, rgba })
}

/// Draw `icon`, with `label` under it, on a squircle in the middle of a w*h
/// RGB frame.
pub fn draw(frame: &mut [u8], w: usize, h: usize, icon: &Icon, label: &str) {
    let side = ((h.min(w) as f32 * SIZE) as usize).max(8);
    let (left, top) = ((w - side.min(w)) / 2, (h - side.min(h)) / 2);
    let half = side as f32 / 2.0;

    // The squircle |x|^n + |y|^n <= 1, with each edge pixel 4x4 supersampled
    // so the curve is smooth.
    const SS: usize = 4;
    let inside = |x: f32, y: f32| {
        let (u, v) = ((x - half).abs() / half, (y - half).abs() / half);
        u.powf(ROUNDNESS) + v.powf(ROUNDNESS) <= 1.0
    };
    for y in 0..side.min(h - top) {
        for x in 0..side.min(w - left) {
            let hits = (0..SS * SS)
                .filter(|i| {
                    let (sx, sy) = ((i % SS) as f32 + 0.5, (i / SS) as f32 + 0.5);
                    inside(x as f32 + sx / SS as f32, y as f32 + sy / SS as f32)
                })
                .count();
            if hits > 0 {
                let a = BACKDROP_ALPHA * hits as f32 / (SS * SS) as f32;
                blend(&mut frame[((top + y) * w + left + x) * 3..][..3], BACKDROP, a);
            }
        }
    }

    // The name's size: whole-number scaling of the 8x8 font, chosen so the
    // longest mode name fits.
    let names = MODES.iter().map(|m| m.name()).chain(STRATEGIES.iter().map(|s| s.name()));
    let longest = names.map(|n| n.chars().count()).max().unwrap_or(1);
    let ts = ((side as f32 * LABEL_SHARE / (longest * 8) as f32) as usize).max(1);
    let (text_h, gap) = (8 * ts, 3 * ts);
    let pad = (side as f32 * PAD_SHARE) as usize;

    // The icon, scaled by a whole number so its pixels stay even, in
    // whatever room the name leaves.
    let room = side.saturating_sub(2 * pad + gap + text_h) as f32;
    let target = (side as f32 * ICON_SHARE).min(room);
    let k = ((target / icon.w.max(icon.h) as f32).floor() as usize).max(1);
    let (iw, ih) = (icon.w * k, icon.h * k);
    // Icon, gap and name, centred together.
    let ix = left + side.saturating_sub(iw) / 2;
    let iy = top + side.saturating_sub(ih + gap + text_h) / 2;
    for y in 0..ih.min(h.saturating_sub(iy)) {
        for x in 0..iw.min(w.saturating_sub(ix)) {
            let p = &icon.rgba[((y / k) * icon.w + x / k) * 4..][..4];
            if p[3] > 0 {
                blend(&mut frame[((iy + y) * w + ix + x) * 3..][..3], [p[0], p[1], p[2]], p[3] as f32 / 255.0);
            }
        }
    }

    // The name, centred under the icon.
    let glyphs: Vec<[u8; 8]> = compose(label).filter_map(glyph).collect();
    let tx = left + side.saturating_sub(glyphs.len() * 8 * ts) / 2;
    let ty = iy + ih + gap;
    for (i, g) in glyphs.iter().enumerate() {
        for (row, bits) in g.iter().enumerate() {
            for col in (0..8).filter(|col| bits >> col & 1 == 1) {
                let (gx, gy) = (tx + (i * 8 + col) * ts, ty + row * ts);
                for py in gy..(gy + ts).min(h) {
                    for px in gx..(gx + ts).min(w) {
                        frame[(py * w + px) * 3..][..3].copy_from_slice(&LABEL);
                    }
                }
            }
        }
    }
}

const MODES: [Mode; 6] = [Mode::All, Mode::Spring, Mode::Summer, Mode::Autumn, Mode::Winter, Mode::Favorites];
const STRATEGIES: [Strategy; 3] = [Strategy::Random, Strategy::Chronological, Strategy::Jump];

fn blend(dst: &mut [u8], src: [u8; 3], a: f32) {
    for c in 0..3 {
        dst[c] = (dst[c] as f32 * (1.0 - a) + src[c] as f32 * a + 0.5) as u8;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_decodes() {
        let icons = Icons::load().unwrap();
        let all = MODES.map(|m| icons.mode(m)).into_iter().chain(STRATEGIES.map(|s| icons.strategy(s)));
        for icon in all {
            assert_eq!(icon.rgba.len(), icon.w * icon.h * 4);
        }
    }

    #[test]
    fn draws_on_tiny_and_normal_frames() {
        let icons = Icons::load().unwrap();
        for (w, h) in [(1920, 1080), (800, 480), (10, 10)] {
            let mut frame = vec![0u8; w * h * 3];
            draw(&mut frame, w, h, icons.mode(Mode::All), Mode::All.name());
            // Left of the icon, still on the squircle: no longer black.
            let side = ((h as f32 * SIZE) as usize).max(8);
            let c = ((h / 2) * w + (w - side) / 2 + side / 10) * 3;
            assert!(frame[c..c + 3].iter().all(|&v| v > 100), "{w}x{h}");
            // The corner is untouched.
            assert_eq!(&frame[..3], &[0, 0, 0]);
        }
    }
}
