#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;

use eframe::egui;

fn build_app_icon() -> egui::IconData {
    const SIZE: usize = 32;
    let mut rgba = vec![0u8; SIZE * SIZE * 4];
    let center = (SIZE as f32 - 1.0) * 0.5;
    for y in 0..SIZE {
        for x in 0..SIZE {
            let idx = (y * SIZE + x) * 4;
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = (dx * dx + dy * dy).sqrt();
            let corner_x = (x as f32 - center).abs().max(0.0);
            let corner_y = (y as f32 - center).abs().max(0.0);
            // Rounded square alpha mask (radius ~6 px)
            let qx = (corner_x - 10.0).max(0.0);
            let qy = (corner_y - 10.0).max(0.0);
            let sdf = (qx * qx + qy * qy).sqrt() - 5.5;
            if sdf > 0.7 {
                continue;
            }
            let alpha = ((0.7 - sdf).clamp(0.0, 1.0) * 255.0) as u8;
            let t = ((x + y) as f32 / ((SIZE - 1) * 2) as f32).clamp(0.0, 1.0);
            // Vice Sunset gradient: #FF4E88 -> #FF9A44 -> #9B6BFF
            let (mut r, mut g, mut b) = if t < 0.5 {
                let u = t * 2.0;
                (255.0, 78.0 + (154.0 - 78.0) * u, 136.0 + (68.0 - 136.0) * u)
            } else {
                let u = (t - 0.5) * 2.0;
                (
                    255.0 + (155.0 - 255.0) * u,
                    154.0 + (107.0 - 154.0) * u,
                    68.0 + (255.0 - 68.0) * u,
                )
            };
            // Subtle dark vinyl disc rings inside
            if dist < 11.2 {
                r = 16.0 + r * 0.10;
                g = 18.0 + g * 0.10;
                b = 26.0 + b * 0.10;
                if (dist - 8.2).abs() < 0.7 || (dist - 5.6).abs() < 0.55 {
                    r += 42.0;
                    g += 46.0;
                    b += 60.0;
                }
            }
            if dist < 3.4 {
                r = 255.0;
                g = 112.0;
                b = 148.0;
            }
            if dist < 1.3 {
                r = 14.0;
                g = 16.0;
                b = 22.0;
            }
            rgba[idx] = r.clamp(0.0, 255.0) as u8;
            rgba[idx + 1] = g.clamp(0.0, 255.0) as u8;
            rgba[idx + 2] = b.clamp(0.0, 255.0) as u8;
            rgba[idx + 3] = alpha;
        }
    }
    egui::IconData {
        rgba,
        width: SIZE as u32,
        height: SIZE as u32,
    }
}

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1200.0, 780.0])
            .with_min_inner_size([940.0, 620.0])
            .with_icon(build_app_icon())
            .with_title("GTA VI Custom Radio — 自定义电台管理器"),
        ..Default::default()
    };

    eframe::run_native(
        "GTA VI Custom Radio",
        options,
        Box::new(|cc| Ok(Box::new(app::RadioManagerApp::new(cc)))),
    )
}
