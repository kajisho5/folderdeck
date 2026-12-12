// Windows でコンソール画面を出さない
#![cfg_attr(windows, windows_subsystem = "windows")]

mod ui;

fn main() -> eframe::Result {
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon-256.png")).ok();
    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_title("フォルダ→パワポ")
        .with_inner_size([720.0, 560.0])
        .with_min_inner_size([640.0, 540.0])
        .with_drag_and_drop(true);
    if let Some(icon) = icon {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    eframe::run_native("folderdeck", options, Box::new(|cc| Ok(Box::new(ui::App::new(cc)))))
}
