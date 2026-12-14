//! Custom station cover art loader (`256x256` RGBA Lanczos3) and Rockstar-style monochrome fallback.

use std::path::{Path, PathBuf};

use image::imageops::FilterType;
use image::{GenericImageView, ImageReader};

use crate::config::StationConfig;

/// Target square dimension (in pixels) for processed station cover textures.
pub const COVER_SIZE: u32 = 256;

const SUPPORTED_ICON_EXTENSIONS: [&str; 5] = ["png", "jpg", "jpeg", "bmp", "webp"];

/// Processed `256x256` RGBA8 station cover image ready for GPU texture upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoverImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Loads and normalizes a station's cover image to `256x256` RGBA, or generates a deterministic
/// high-contrast monochrome geometric Rockstar-style fallback when no valid image exists.
pub fn load_or_generate_cover(station: &StationConfig, game_root: &Path) -> CoverImage {
    for candidate in cover_candidates(station, game_root) {
        if let Some(cover) = try_load_cover_file(&candidate) {
            return cover;
        }
    }
    generate_monochrome_cover(station)
}

fn resolve_path(raw: &str, base: &Path) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = Path::new(trimmed);
    if path.is_absolute() {
        Some(path.to_path_buf())
    } else {
        Some(base.join(path))
    }
}

fn cover_candidates(station: &StationConfig, game_root: &Path) -> Vec<PathBuf> {
    let mut candidates = Vec::with_capacity(8);
    let folder_path = resolve_path(&station.folder, game_root);

    if let Some(icon_raw) = resolve_path(&station.icon, game_root) {
        candidates.push(icon_raw);
        let icon_rel = Path::new(station.icon.trim());
        if !icon_rel.is_absolute() {
            if let Some(ref folder) = folder_path {
                candidates.push(folder.join(icon_rel));
            }
        }
    }

    if let Some(ref folder) = folder_path {
        for ext in SUPPORTED_ICON_EXTENSIONS {
            candidates.push(folder.join(format!("icon.{ext}")));
        }
    }

    candidates
}

fn try_load_cover_file(path: &Path) -> Option<CoverImage> {
    if !path.is_file() {
        return None;
    }
    let reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let img = reader.decode().ok()?;
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return None;
    }

    let side = w.min(h);
    let x = (w - side) / 2;
    let y = (h - side) / 2;
    let cropped = img.crop_imm(x, y, side, side);

    let resized = if cropped.width() == COVER_SIZE && cropped.height() == COVER_SIZE {
        cropped
    } else {
        cropped.resize_exact(COVER_SIZE, COVER_SIZE, FilterType::Lanczos3)
    };

    Some(CoverImage {
        width: COVER_SIZE,
        height: COVER_SIZE,
        rgba: resized.to_rgba8().into_raw(),
    })
}

fn generate_monochrome_cover(station: &StationConfig) -> CoverImage {
    let hash = fnv1a_64(&station.id, &station.name);
    let variant = (hash % 4) as u8;
    let angle_bias = (((hash >> 4) & 0x0F) as f32 / 15.0) * std::f32::consts::TAU;
    let barcode_bits = ((hash >> 8) & 0xFFFF) as u16;

    let size = COVER_SIZE as usize;
    let mut rgba = Vec::with_capacity(size * size * 4);
    let center = (COVER_SIZE as f32 - 1.0) * 0.5;

    for py in 0..COVER_SIZE {
        for px in 0..COVER_SIZE {
            let x = px as f32;
            let y = py as f32;
            let dx = x - center;
            let dy = y - center;
            let r = (dx * dx + dy * dy).sqrt();

            // Dark charcoal canvas with subtle radial vignette
            let vignette = (1.0 - (r / 180.0).min(1.0) * 0.35).clamp(0.65, 1.0);
            let mut luma = 18.0 * vignette;

            // Minimal Rockstar-style outer frame (inset 14 px, 2 px stroke)
            let edge_dist = (x.min(255.0 - x)).min(y.min(255.0 - y));
            let frame_cov = stroke_cov((edge_dist - 14.0).abs(), 1.1);
            luma = mix(luma, 236.0, frame_cov);

            // Inner hairline border at 22 px inset
            let inner_cov = stroke_cov((edge_dist - 22.0).abs(), 0.65);
            luma = mix(luma, 76.0, inner_cov);

            // Corner alignment ticks (top-left & bottom-right)
            if (x < 34.0 && y < 34.0 && edge_dist > 7.0 && edge_dist < 10.0)
                || (x > 221.0 && y > 221.0 && edge_dist > 7.0 && edge_dist < 10.0)
            {
                luma = mix(luma, 190.0, 0.85);
            }

            // Station-variant centerpiece geometry
            match variant {
                0 => {
                    // Concentric broadcast rings + radial pulse notches
                    for &(ring_r, width, bright) in
                        &[(30.0, 1.4, 235.0), (54.0, 1.8, 245.0), (78.0, 1.1, 145.0)]
                    {
                        let cov = stroke_cov((r - ring_r).abs(), width);
                        luma = mix(luma, bright, cov);
                    }
                    let core = fill_cov(r, 11.0);
                    luma = mix(luma, 244.0, core);
                    let ang = dy.atan2(dx) - angle_bias;
                    if (40.0..=92.0).contains(&r) && ang.cos().abs() > 0.985 {
                        luma = mix(luma, 225.0, 0.9);
                    }
                }
                1 => {
                    // Vinyl grooves + diagonal tone-arm slash + spindle
                    for step in 0..5 {
                        let ring_r = 34.0 + (step as f32) * 12.0;
                        let cov = stroke_cov((r - ring_r).abs(), 0.9);
                        luma = mix(luma, if step % 2 == 0 { 165.0 } else { 95.0 }, cov);
                    }
                    let outer_ring = stroke_cov((r - 88.0).abs(), 2.0);
                    luma = mix(luma, 244.0, outer_ring);
                    let line_d = ((dx * angle_bias.cos() + dy * angle_bias.sin())
                        - (dx * -angle_bias.sin() + dy * angle_bias.cos()) * 0.15)
                        .abs();
                    if r > 18.0 && r < 96.0 {
                        luma = mix(luma, 238.0, stroke_cov(line_d, 1.8));
                    }
                    luma = mix(luma, 246.0, fill_cov(r, 9.0));
                    luma = mix(luma, 16.0, fill_cov(r, 3.5));
                }
                2 => {
                    // Precision diamond reticle + signal bars
                    let manhattan = dx.abs() + dy.abs();
                    luma = mix(luma, 240.0, stroke_cov((manhattan - 86.0).abs(), 1.8));
                    luma = mix(luma, 130.0, stroke_cov((manhattan - 58.0).abs(), 1.0));
                    luma = mix(luma, 220.0, stroke_cov((r - 36.0).abs(), 1.3));
                    if dx.abs() < 3.0 && dy.abs() < 24.0 || dy.abs() < 3.0 && dx.abs() < 24.0 {
                        luma = mix(luma, 245.0, 0.9);
                    }
                }
                _ => {
                    // Split geometric emblem + minimal wave bars
                    let outer = stroke_cov((r - 82.0).abs(), 2.0);
                    luma = mix(luma, 242.0, outer);
                    if r < 74.0 {
                        let rot = dx * angle_bias.cos() + dy * angle_bias.sin();
                        if rot > 2.0 {
                            let stripe = ((dx - dy).rem_euclid(12.0)) < 4.0;
                            luma = mix(luma, if stripe { 195.0 } else { 32.0 }, 0.85);
                        } else if rot < -2.0 {
                            luma = mix(luma, 232.0, fill_cov((r - 44.0).abs(), 4.5));
                        }
                    }
                    luma = mix(luma, 246.0, fill_cov(r, 8.0));
                }
            }

            // Deterministic 16-bit notch barcode near the lower frame border
            if (226.0..=233.0).contains(&y) && (48.0..208.0).contains(&x) {
                let slot = ((x - 48.0) / 10.0) as usize;
                let local_x = (x - 48.0) % 10.0;
                if slot < 16 && local_x < 6.0 && ((barcode_bits >> slot) & 1) == 1 {
                    luma = mix(luma, 224.0, 0.95);
                }
            }

            let byte = luma.round().clamp(0.0, 255.0) as u8;
            rgba.extend_from_slice(&[byte, byte, byte, 255]);
        }
    }

    CoverImage {
        width: COVER_SIZE,
        height: COVER_SIZE,
        rgba,
    }
}

#[inline]
fn stroke_cov(dist: f32, half_width: f32) -> f32 {
    (1.0 - (dist - half_width).max(0.0) / 1.2).clamp(0.0, 1.0)
}

#[inline]
fn fill_cov(dist: f32, radius: f32) -> f32 {
    (1.0 - (dist - radius).max(0.0) / 1.2).clamp(0.0, 1.0)
}

#[inline]
fn mix(base: f32, overlay: f32, alpha: f32) -> f32 {
    base + (overlay - base) * alpha
}

fn fnv1a_64(id: &str, name: &str) -> u64 {
    let mut hash: u64 = 0xCBF2_9CE4_8422_2325;
    let feed = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= b as u64;
            *h = h.wrapping_mul(0x0100_0000_01B3);
        }
    };
    if id.is_empty() && name.is_empty() {
        feed(&mut hash, b"custom_radio");
    } else {
        feed(&mut hash, id.as_bytes());
        feed(&mut hash, &[0xFF]);
        feed(&mut hash, name.as_bytes());
    }
    hash
}

#[cfg(test)]
mod tests {
    use std::fs;

    use image::{ImageFormat, RgbImage, RgbaImage};

    use super::*;
    use crate::config::PlaybackMode;

    #[test]
    fn test_autodetect_jpg_and_webp_covers() {
        let pid = std::process::id();
        let root = std::env::temp_dir().join(format!("gta6_cover_formats_{pid}"));
        let _ = fs::remove_dir_all(&root);
        let jpg_dir = root.join("JpgStation");
        let webp_dir = root.join("WebpStation");
        fs::create_dir_all(&jpg_dir).expect("mkdir jpg");
        fs::create_dir_all(&webp_dir).expect("mkdir webp");

        let jpg_img = RgbImage::from_pixel(128, 64, image::Rgb([220, 140, 20]));
        jpg_img
            .save_with_format(jpg_dir.join("icon.jpg"), ImageFormat::Jpeg)
            .expect("save icon.jpg");

        let webp_img = RgbaImage::from_pixel(64, 128, image::Rgba([40, 210, 180, 255]));
        webp_img
            .save_with_format(webp_dir.join("icon.webp"), ImageFormat::WebP)
            .expect("save icon.webp");

        let jpg_station = StationConfig {
            id: "jpg".to_owned(),
            name: "JPG".to_owned(),
            folder: "JpgStation".to_owned(),
            icon: String::new(),
            mode: PlaybackMode::Shuffle,
            volume: 1.0,
            enabled: true,
        };
        let webp_station = StationConfig {
            id: "webp".to_owned(),
            name: "WebP".to_owned(),
            folder: "WebpStation".to_owned(),
            icon: String::new(),
            mode: PlaybackMode::Shuffle,
            volume: 1.0,
            enabled: true,
        };

        let jpg_cover = load_or_generate_cover(&jpg_station, &root);
        assert_eq!(jpg_cover.rgba.len(), 256 * 256 * 4);
        let center_idx = ((128 * 256 + 128) * 4) as usize;
        assert!(jpg_cover.rgba[center_idx] > 180);
        assert!(jpg_cover.rgba[center_idx + 2] < 60);

        let webp_cover = load_or_generate_cover(&webp_station, &root);
        assert_eq!(webp_cover.rgba.len(), 256 * 256 * 4);
        assert!(webp_cover.rgba[center_idx] < 70);
        assert!(webp_cover.rgba[center_idx + 1] > 180);
        assert!(webp_cover.rgba[center_idx + 2] > 150);

        let _ = fs::remove_dir_all(&root);
    }
}
