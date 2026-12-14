use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use radio_core::config::{PlaybackMode, StationConfig};
use radio_core::cover::{load_or_generate_cover, CoverImage};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("gta6_radio_cover_{prefix}_{pid}_{id}"));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let mut s1 = 1u32;
    let mut s2 = 0u32;
    for &b in data {
        s1 = (s1 + b as u32) % 65521;
        s2 = (s2 + s1) % 65521;
    }
    (s2 << 16) | s1
}

fn push_png_chunk(out: &mut Vec<u8>, tag: &[u8; 4], payload: &[u8]) {
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(tag);
    out.extend_from_slice(payload);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn write_rgba_png(
    path: &std::path::Path,
    width: u32,
    height: u32,
    pixel_fn: impl Fn(u32, u32) -> [u8; 4],
) {
    let mut raw = Vec::with_capacity((height as usize) * (1 + width as usize * 4));
    for y in 0..height {
        raw.push(0); // filter: None
        for x in 0..width {
            raw.extend_from_slice(&pixel_fn(x, y));
        }
    }

    let mut zlib = Vec::with_capacity(raw.len() + 64);
    zlib.extend_from_slice(&[0x78, 0x01]); // zlib header (no compression)
    let mut offset = 0usize;
    while offset < raw.len() {
        let end = (offset + 65_535).min(raw.len());
        let is_last = u8::from(end == raw.len());
        let len = (end - offset) as u16;
        let nlen = !len;
        zlib.push(is_last);
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&nlen.to_le_bytes());
        zlib.extend_from_slice(&raw[offset..end]);
        offset = end;
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(6); // color type: RGBA
    ihdr.push(0); // compression
    ihdr.push(0); // filter
    ihdr.push(0); // interlace

    let mut png = Vec::new();
    png.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);
    push_png_chunk(&mut png, b"IHDR", &ihdr);
    push_png_chunk(&mut png, b"IDAT", &zlib);
    push_png_chunk(&mut png, b"IEND", &[]);
    fs::write(path, png).expect("write png");
}

fn write_solid_bmp(path: &std::path::Path, width: u32, height: u32, rgb: [u8; 3]) {
    let row_bytes = (width as usize) * 3;
    let padded_row = (row_bytes + 3) & !3;
    let pixel_size = padded_row * (height as usize);
    let file_size = 54 + pixel_size;

    let mut bmp = Vec::with_capacity(file_size);
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&(file_size as u32).to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes());
    bmp.extend_from_slice(&54u32.to_le_bytes());
    // DIB header (BITMAPINFOHEADER)
    bmp.extend_from_slice(&40u32.to_le_bytes());
    bmp.extend_from_slice(&(width as i32).to_le_bytes());
    bmp.extend_from_slice(&(height as i32).to_le_bytes());
    bmp.extend_from_slice(&1u16.to_le_bytes());
    bmp.extend_from_slice(&24u16.to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes());
    bmp.extend_from_slice(&(pixel_size as u32).to_le_bytes());
    bmp.extend_from_slice(&2835i32.to_le_bytes());
    bmp.extend_from_slice(&2835i32.to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes());

    let pad = padded_row - row_bytes;
    for _ in 0..height {
        for _ in 0..width {
            bmp.extend_from_slice(&[rgb[2], rgb[1], rgb[0]]); // BGR
        }
        bmp.resize(bmp.len() + pad, 0);
    }

    fs::write(path, bmp).expect("write bmp");
}

fn make_station(id: &str, name: &str, folder: &str, icon: &str) -> StationConfig {
    StationConfig {
        id: id.to_owned(),
        name: name.to_owned(),
        folder: folder.to_owned(),
        icon: icon.to_owned(),
        mode: PlaybackMode::Shuffle,
        volume: 1.0,
        enabled: true,
    }
}

fn pixel_at(cover: &CoverImage, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y * cover.width + x) * 4) as usize;
    [
        cover.rgba[idx],
        cover.rgba[idx + 1],
        cover.rgba[idx + 2],
        cover.rgba[idx + 3],
    ]
}

#[test]
fn test_cover_crop_resize_256_and_monochrome_fallback() {
    let dir = TempDir::new("cover");

    // 1. Wide 400x200 asymmetric PNG: left red [0..100), center green [100..300), right blue [300..400)
    let wide_png = dir.join("wide.png");
    write_rgba_png(&wide_png, 400, 200, |x, _y| {
        if x < 100 {
            [240, 20, 20, 255]
        } else if x < 300 {
            [20, 230, 40, 255]
        } else {
            [20, 30, 240, 255]
        }
    });

    let explicit_station = make_station("night_drive", "Night Drive FM", "", "wide.png");
    let cover = load_or_generate_cover(&explicit_station, &dir.path);
    assert_eq!(cover.width, 256);
    assert_eq!(cover.height, 256);
    assert_eq!(cover.rgba.len(), 256 * 256 * 4);

    // Center-crop must discard left red and right blue bands, leaving green across the square.
    for (x, y) in [(16, 16), (128, 128), (240, 240)] {
        let [r, g, b, a] = pixel_at(&cover, x, y);
        assert!(
            g > 200 && r < 50 && b < 70 && a == 255,
            "expected center-cropped green at ({x},{y}), got [{r}, {g}, {b}, {a}]"
        );
    }

    // 2. Missing cover -> deterministic high-contrast monochrome geometric Rockstar-style fallback
    let empty_dir = dir.join("EmptyStation");
    fs::create_dir_all(&empty_dir).expect("create empty station dir");
    let station_a = make_station("night_drive", "Night Drive FM", "EmptyStation", "");
    let station_b = make_station("city_pop", "Vice City Pop", "EmptyStation", "");

    let fallback_a1 = load_or_generate_cover(&station_a, &dir.path);
    let fallback_a2 = load_or_generate_cover(&station_a, &dir.path);
    let fallback_b = load_or_generate_cover(&station_b, &dir.path);

    assert_eq!(fallback_a1.width, 256);
    assert_eq!(fallback_a1.height, 256);
    assert_eq!(fallback_a1.rgba.len(), 262_144);
    assert_eq!(
        fallback_a1.rgba, fallback_a2.rgba,
        "fallback cover must be deterministic for the same station"
    );
    assert_ne!(
        fallback_a1.rgba, fallback_b.rgba,
        "distinct stations should generate subtly distinct fallback geometry"
    );

    for (label, img) in [("station_a", &fallback_a1), ("station_b", &fallback_b)] {
        let mut min_luma = 255u8;
        let mut max_luma = 0u8;
        for px in img.rgba.as_chunks::<4>().0 {
            assert_eq!(px[0], px[1], "{label} fallback must be monochrome (R!=G)");
            assert_eq!(px[1], px[2], "{label} fallback must be monochrome (G!=B)");
            assert_eq!(px[3], 255, "{label} fallback alpha must be opaque");
            min_luma = min_luma.min(px[0]);
            max_luma = max_luma.max(px[0]);
        }
        assert!(
            max_luma - min_luma >= 180,
            "{label} fallback must be high-contrast monochrome, got range {min_luma}..={max_luma}"
        );
    }

    // 3. Auto-detection of <folder>/icon.bmp and <folder>/icon.png
    let bmp_dir = dir.join("BmpStation");
    fs::create_dir_all(&bmp_dir).expect("create bmp station dir");
    write_solid_bmp(&bmp_dir.join("icon.bmp"), 64, 64, [15, 210, 230]);
    let bmp_station = make_station("bmp_station", "BMP Station", "BmpStation", "");
    let bmp_cover = load_or_generate_cover(&bmp_station, &dir.path);
    assert_eq!(bmp_cover.width, 256);
    assert_eq!(bmp_cover.height, 256);
    let [r, g, b, a] = pixel_at(&bmp_cover, 128, 128);
    assert!(
        r < 35 && g > 190 && b > 210 && a == 255,
        "expected auto-detected icon.bmp cyan pixel, got [{r}, {g}, {b}, {a}]"
    );
}
