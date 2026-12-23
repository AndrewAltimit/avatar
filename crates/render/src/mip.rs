//! Mip chains on the CPU: averaged in linear light, colours weighted by alpha, and the share of
//! texels that pass the alpha cutout kept from level to level.

use std::borrow::Cow;
use std::sync::OnceLock;

/// One mip level, RGBA8 sRGB.
pub(crate) struct Level<'a> {
    pub width: u32,
    pub height: u32,
    pub rgba: Cow<'a, [u8]>,
}

/// Alpha at or above this is drawn; matches the shader's 0.5.
const CUTOFF: u8 = 128;

/// sRGB byte → linear, and linear (in 4095ths) → sRGB byte.
fn tables() -> &'static ([f32; 256], [u8; 4096]) {
    static TABLES: OnceLock<([f32; 256], [u8; 4096])> = OnceLock::new();
    TABLES.get_or_init(|| {
        let encode = |i: usize| {
            let l = i as f32 / 4095.0;
            let s = if l <= 0.003_130_8 {
                l * 12.92
            } else {
                1.055 * l.powf(1.0 / 2.4) - 0.055
            };
            (s * 255.0).round() as u8
        };
        (
            std::array::from_fn(|i| crate::srgb_to_linear(i as f32 / 255.0)),
            std::array::from_fn(encode),
        )
    })
}

/// The full chain down to 1×1, `rgba` (at least `width * height * 4` bytes) being level 0.
pub(crate) fn chain(width: u32, height: u32, rgba: Cow<'_, [u8]>) -> Vec<Level<'_>> {
    let kept = coverage(&rgba);
    let mut levels = vec![Level {
        width,
        height,
        rgba,
    }];
    while let Some(last) = levels.last().filter(|l| l.width.max(l.height) > 1) {
        let mut next = halve(last);
        if kept > 0.0 && kept < 1.0 {
            keep_coverage(next.rgba.to_mut(), kept);
        }
        levels.push(next);
    }
    levels
}

/// Share of texels that pass the cutout.
fn coverage(rgba: &[u8]) -> f32 {
    let texels = rgba.as_chunks::<4>().0;
    texels.iter().filter(|t| t[3] >= CUTOFF).count() as f32 / texels.len().max(1) as f32
}

/// Scale alpha so that `kept` of the texels pass the cutout. Averaging alone thins hair strands out
/// until they fall below it and vanish at a distance.
fn keep_coverage(rgba: &mut [u8], kept: f32) {
    let texels = rgba.as_chunks_mut::<4>().0;
    let mut histogram = [0usize; 256];
    for t in texels.iter() {
        histogram[t[3] as usize] += 1;
    }
    let want = (kept * texels.len() as f32).round() as usize;
    let mut passing = 0;
    // The highest alpha that lets enough texels through; 0 never passes.
    let threshold = (1..256usize)
        .rev()
        .find(|&a| {
            passing += histogram[a];
            passing >= want.max(1)
        })
        .unwrap_or(1);
    let scale = CUTOFF as f32 / threshold as f32;
    for t in texels {
        t[3] = (t[3] as f32 * scale).round().min(255.0) as u8;
    }
}

fn halve<'a>(src: &Level) -> Level<'a> {
    let (linear, encoded) = tables();
    let (width, height) = ((src.width / 2).max(1), (src.height / 2).max(1));
    let texels = src.rgba.as_chunks::<4>().0;
    let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
    for y in 0..height {
        for x in 0..width {
            let mut weighted = [0.0f32; 3];
            let mut plain = [0.0f32; 3];
            let mut alpha = 0.0f32;
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let sx = (x * 2 + dx).min(src.width - 1) as usize;
                let sy = (y * 2 + dy).min(src.height - 1) as usize;
                let t = texels[sy * src.width as usize + sx];
                let a = t[3] as f32;
                for c in 0..3 {
                    let l = linear[t[c] as usize];
                    weighted[c] += l * a;
                    plain[c] += l;
                }
                alpha += a;
            }
            for c in 0..3 {
                let l = if alpha > 0.0 {
                    weighted[c] / alpha
                } else {
                    plain[c] / 4.0
                };
                rgba.push(encoded[(l * 4095.0).round().min(4095.0) as usize]);
            }
            rgba.push((alpha / 4.0).round() as u8);
        }
    }
    Level {
        width,
        height,
        rgba: Cow::Owned(rgba),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(width: u32, height: u32, f: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
        (0..height)
            .flat_map(|y| (0..width).flat_map(|x| f(x, y)).collect::<Vec<_>>())
            .collect()
    }

    #[test]
    fn averages_in_linear_light_down_to_one_texel() {
        let checker = image(8, 4, |x, y| {
            let v = if (x + y) % 2 == 0 { 255 } else { 0 };
            [v, v, v, 255]
        });
        let levels = chain(8, 4, checker.into());
        let sizes: Vec<_> = levels.iter().map(|l| (l.width, l.height)).collect();
        assert_eq!(sizes, [(8, 4), (4, 2), (2, 1), (1, 1)]);
        // Half the light is sRGB 188, not 128.
        assert_eq!(levels[3].rgba[..], [188, 188, 188, 255]);
    }

    #[test]
    fn transparent_texels_do_not_bleed_and_strands_survive() {
        // One opaque red column in four, the rest transparent green.
        let strands = image(64, 64, |x, _| {
            if x % 4 == 0 {
                [255, 0, 0, 255]
            } else {
                [0, 255, 0, 0]
            }
        });
        let levels = chain(64, 64, strands.into());
        for l in &levels {
            assert!(coverage(&l.rgba) >= 0.25, "{}x{}", l.width, l.height);
        }
        assert_eq!(levels[1].rgba[..3], [255, 0, 0]);
    }
}
