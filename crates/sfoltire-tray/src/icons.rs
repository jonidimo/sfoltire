//! Built-in 32×32 RGBA tray badge matching the web favicon emblem: a dark
//! rounded tile with the teal "S" mark and a coloured status dot.

use crate::health::Health;

pub const ICON_SIZE: u32 = 32;

const BG: [u8; 4] = [15, 23, 32, 255];
const BG_EDGE: [u8; 4] = [30, 58, 74, 255];
const LETTER: [u8; 4] = [94, 234, 212, 255];

const TILE_RADIUS: f32 = 7.0;
const STROKE_RADIUS: f32 = 2.3;
const SUBSAMPLES: u32 = 4;

const S_PATH: &[[f32; 8]] = &[
    [18.5, 6.5, 17.0, 4.5, 14.5, 3.8, 12.0, 4.0],
    [12.0, 4.0, 9.0, 4.2, 7.8, 6.0, 7.8, 8.2],
    [7.8, 8.2, 7.8, 10.5, 9.5, 11.5, 12.5, 12.3],
    [12.5, 12.3, 15.8, 13.2, 18.5, 14.0, 18.5, 16.5],
    [18.5, 16.5, 18.5, 18.8, 16.0, 19.8, 13.0, 19.8],
    [13.0, 19.8, 10.5, 19.8, 8.6, 19.0, 7.2, 17.4],
];

fn put(px: &mut [u8], x: i32, y: i32, rgba: [u8; 4]) {
    if !(0..ICON_SIZE as i32).contains(&x) || !(0..ICON_SIZE as i32).contains(&y) {
        return;
    }
    let idx = ((y as u32 * ICON_SIZE + x as u32) * 4) as usize;
    px[idx..idx + 4].copy_from_slice(&rgba);
}

fn tile_sdf(x: f32, y: f32) -> f32 {
    let half = ICON_SIZE as f32 / 2.0;
    let inner = half - TILE_RADIUS;
    let dx = (x - half).abs() - inner;
    let dy = (y - half).abs() - inner;
    let outside = (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt();
    outside + dx.max(dy).min(0.0) - TILE_RADIUS
}

fn flatten_s_path() -> Vec<(f32, f32)> {
    let mut pts = Vec::new();
    for &[x0, y0, x1, y1, x2, y2, x3, y3] in S_PATH {
        for step in 0..=16 {
            let t = step as f32 / 16.0;
            let mt = 1.0 - t;
            let x =
                mt * mt * mt * x0 + 3.0 * mt * mt * t * x1 + 3.0 * mt * t * t * x2 + t * t * t * x3;
            let y =
                mt * mt * mt * y0 + 3.0 * mt * mt * t * y1 + 3.0 * mt * t * t * y2 + t * t * t * y3;
            pts.push((x, y));
        }
    }
    pts
}

fn dist_to_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let vx = bx - ax;
    let vy = by - ay;
    let len2 = vx * vx + vy * vy;
    let t = if len2 > 0.0 {
        ((px - ax) * vx + (py - ay) * vy) / len2
    } else {
        0.0
    };
    let t = t.clamp(0.0, 1.0);
    let cx = ax + t * vx;
    let cy = ay + t * vy;
    ((px - cx).powi(2) + (py - cy).powi(2)).sqrt()
}

fn dist_to_s(x: f32, y: f32, pts: &[(f32, f32)]) -> f32 {
    let mut best = f32::MAX;
    for pair in pts.windows(2) {
        let d = dist_to_segment(x, y, pair[0].0, pair[0].1, pair[1].0, pair[1].1);
        if d < best {
            best = d;
        }
    }
    best
}

fn blend(base: [u8; 4], top: [u8; 4], cov: f32) -> [u8; 4] {
    let a = cov.clamp(0.0, 1.0);
    [
        (base[0] as f32 * (1.0 - a) + top[0] as f32 * a).round() as u8,
        (base[1] as f32 * (1.0 - a) + top[1] as f32 * a).round() as u8,
        (base[2] as f32 * (1.0 - a) + top[2] as f32 * a).round() as u8,
        255,
    ]
}

/// Generate the icon pixels for a status colour.
pub fn badge_rgba(health: Health) -> Vec<u8> {
    let mut px = vec![0u8; (ICON_SIZE * ICON_SIZE * 4) as usize];
    let pts = flatten_s_path();
    let n = (SUBSAMPLES * SUBSAMPLES) as f32;

    for y in 0..ICON_SIZE as i32 {
        for x in 0..ICON_SIZE as i32 {
            let mut inside = 0u32;
            let mut ink = 0u32;
            let mut edge = 0u32;
            for sy in 0..SUBSAMPLES {
                for sx in 0..SUBSAMPLES {
                    let fx = x as f32 + (sx as f32 + 0.5) / SUBSAMPLES as f32;
                    let fy = y as f32 + (sy as f32 + 0.5) / SUBSAMPLES as f32;
                    let d = tile_sdf(fx, fy);
                    if d <= 0.0 {
                        inside += 1;
                        if d >= -1.0 {
                            edge += 1;
                        }
                        if dist_to_s(fx, fy, &pts) <= STROKE_RADIUS {
                            ink += 1;
                        }
                    }
                }
            }
            if inside == 0 {
                continue;
            }
            let tile_cov = inside as f32 / n;
            let base = if edge * 2 >= inside { BG_EDGE } else { BG };
            let mut rgba = blend([0, 0, 0, 255], base, tile_cov);
            rgba[3] = (255.0 * tile_cov).round() as u8;
            if ink > 0 {
                rgba = blend(rgba, LETTER, ink as f32 / inside as f32);
                rgba[3] = (255.0 * tile_cov).round() as u8;
            }
            put(&mut px, x, y, rgba);
        }
    }

    let dot = health.dot_rgb();
    let rgba = [dot[0], dot[1], dot[2], 255];
    let (cx, cy, radius) = (23, 23, 5);
    for y in (cy - radius)..=(cy + radius) {
        for x in (cx - radius)..=(cx + radius) {
            let dx = x - cx;
            let dy = y - cy;
            if dx * dx + dy * dy <= radius * radius {
                put(&mut px, x, y, rgba);
            }
        }
    }

    px
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(px: &[u8], x: u32, y: u32) -> [u8; 4] {
        let idx = ((y * ICON_SIZE + x) * 4) as usize;
        [px[idx], px[idx + 1], px[idx + 2], px[idx + 3]]
    }

    #[test]
    fn icon_is_32x32_rgba_with_transparent_corners() {
        let px = badge_rgba(Health::Green);
        assert_eq!(px.len(), (ICON_SIZE * ICON_SIZE * 4) as usize);
        assert_eq!(pixel(&px, 0, 0)[3], 0);
        assert_eq!(pixel(&px, ICON_SIZE - 1, 0)[3], 0);
    }

    #[test]
    fn status_dot_uses_the_health_colour() {
        let green = badge_rgba(Health::Green);
        let red = badge_rgba(Health::Red);
        let expected_green = Health::Green.dot_rgb();
        let expected_red = Health::Red.dot_rgb();
        assert_eq!(
            pixel(&green, 23, 23),
            [expected_green[0], expected_green[1], expected_green[2], 255]
        );
        assert_eq!(
            pixel(&red, 23, 23),
            [expected_red[0], expected_red[1], expected_red[2], 255]
        );
        assert_ne!(&green[..], &red[..]);
    }

    #[test]
    fn letter_is_drawn_teal() {
        let px = badge_rgba(Health::Amber);
        assert!((0..ICON_SIZE).any(|y| (0..ICON_SIZE).any(|x| pixel(&px, x, y) == LETTER)));
    }

    #[test]
    fn embedded_windows_ico_has_multi_size_brand_frames() {
        let ico = include_bytes!("../assets/sfoltire.ico");
        assert!(ico.len() > 6 + 16 * 5);
        // ICONDIR: reserved = 0, type = 1 (ICO), count = 5 (16, 32, 48, 64, 256)
        assert_eq!(&ico[0..6], &[0, 0, 1, 0, 5, 0]);
        let widths: Vec<u8> = (0..5).map(|i| ico[6 + i * 16]).collect();
        assert_eq!(widths, vec![16, 32, 48, 64, 0]);

        // Verify the 32x32 DIB frame carries both `#0f1720` (BG) and `#5eead4` (LETTER) in BGRA.
        let entry32 = 6 + 16;
        let len32 = u32::from_le_bytes(ico[entry32 + 8..entry32 + 12].try_into().unwrap()) as usize;
        let off32 =
            u32::from_le_bytes(ico[entry32 + 12..entry32 + 16].try_into().unwrap()) as usize;
        let frame32 = &ico[off32..off32 + len32];
        let bg_bgra = [BG[2], BG[1], BG[0], 255];
        let letter_bgra = [LETTER[2], LETTER[1], LETTER[0], 255];
        let xor_pixels = &frame32[40..40 + 32 * 32 * 4];
        let (pixels, rem) = xor_pixels.as_chunks::<4>();
        assert!(rem.is_empty());
        assert!(pixels.contains(&bg_bgra));
        assert!(pixels.contains(&letter_bgra));
    }
}
