#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;

use eframe::egui;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1140.0, 760.0])
            .with_min_inner_size([860.0, 580.0])
            .with_title("GTA 6 自定义电台管理器"),
        ..Default::default()
    };

    eframe::run_native(
        "GTA 6 自定义电台管理器",
        options,
        Box::new(|cc| Ok(Box::new(app::RadioManagerApp::new(cc)))),
    )
}
