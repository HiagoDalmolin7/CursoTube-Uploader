#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
mod app;
mod model;
mod oauth;
mod youtube;
fn main() -> eframe::Result<()> {
    eframe::run_native(
        "CursoTube Uploader",
        eframe::NativeOptions {
            viewport: eframe::egui::ViewportBuilder::default()
                .with_inner_size([1050.0, 730.0])
                .with_min_inner_size([760.0, 560.0]),
            ..Default::default()
        },
        Box::new(|cc| Ok(Box::new(app::App::new(cc)))),
    )
}
