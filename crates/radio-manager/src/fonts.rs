use std::fs;
use std::path::{Path, PathBuf};

use eframe::egui;

const CHINESE_FONT_CANDIDATES: [&str; 4] = ["msyh.ttc", "msyhbd.ttc", "simhei.ttf", "simsun.ttc"];
const CHINESE_FONT_KEY: &str = "chinese_ui";

/// Loads a Windows Chinese UI font (`msyh.ttc`, `msyhbd.ttc`, `simhei.ttf`, or `simsun.ttc`)
/// and prepends it to both Proportional and Monospace font families.
pub fn install_chinese_fonts(ctx: &egui::Context) {
    if let Some(bytes) = load_first_chinese_font_bytes() {
        ctx.set_fonts(build_font_definitions_with_bytes(bytes));
    }
}

fn find_chinese_font_in_dir(fonts_dir: &Path) -> Option<PathBuf> {
    for candidate in CHINESE_FONT_CANDIDATES {
        let path = fonts_dir.join(candidate);
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

fn build_font_definitions_with_bytes(bytes: Vec<u8>) -> egui::FontDefinitions {
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        CHINESE_FONT_KEY.to_owned(),
        egui::FontData::from_owned(bytes),
    );

    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        fonts
            .families
            .entry(family)
            .or_default()
            .insert(0, CHINESE_FONT_KEY.to_owned());
    }

    fonts
}

fn system_fonts_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let default_dir = PathBuf::from(r"C:\Windows\Fonts");
    dirs.push(default_dir.clone());
    if let Ok(windir) = std::env::var("WINDIR") {
        if !windir.trim().is_empty() {
            let win_fonts = PathBuf::from(windir).join("Fonts");
            if win_fonts != default_dir {
                dirs.push(win_fonts);
            }
        }
    }
    dirs
}

fn load_first_chinese_font_bytes() -> Option<Vec<u8>> {
    for dir in system_fonts_dirs() {
        if let Some(path) = find_chinese_font_in_dir(&dir) {
            if let Ok(bytes) = fs::read(path) {
                return Some(bytes);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn test_font_candidate_order_prefers_msyh_then_fallbacks() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir =
            std::env::temp_dir().join(format!("gta6_fonts_test_{}_{}", std::process::id(), nanos));
        fs::create_dir_all(&dir).expect("mkdir fonts");

        assert_eq!(find_chinese_font_in_dir(&dir), None);

        for name in ["simsun.ttc", "simhei.ttf", "msyhbd.ttc", "msyh.ttc"] {
            let candidate = dir.join(name);
            fs::write(&candidate, b"dummy").expect("write dummy font");
            assert_eq!(find_chinese_font_in_dir(&dir), Some(candidate));
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_build_chinese_font_definitions_inserts_first_in_proportional_and_monospace() {
        let defs = build_font_definitions_with_bytes(vec![1, 2, 3, 4]);
        assert!(defs.font_data.contains_key(CHINESE_FONT_KEY));
        assert_eq!(
            defs.families
                .get(&egui::FontFamily::Proportional)
                .and_then(|v| v.first())
                .map(String::as_str),
            Some(CHINESE_FONT_KEY)
        );
        assert_eq!(
            defs.families
                .get(&egui::FontFamily::Monospace)
                .and_then(|v| v.first())
                .map(String::as_str),
            Some(CHINESE_FONT_KEY)
        );
    }
}
