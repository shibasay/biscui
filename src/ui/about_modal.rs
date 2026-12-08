use eframe::egui;

use crate::app::ComfyPromptStudioApp;

pub const APP_SHORT_NAME: &str = "BISCUI";
pub const APP_SUBTITLE: &str = "Bridge & Ideation Studio for ComfyUI";
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn show_about_modal(app: &mut ComfyPromptStudioApp, ctx: &egui::Context) {
    let mut open = app.about_open;
    let mut close_clicked = false;

    egui::Window::new("About BISCUI")
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .fixed_size([460.0, 0.0])
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            ui.set_width(440.0);
            ui.add_space(4.0);

            // Header row: icon placeholder + app name & subtitle
            ui.horizontal(|ui| {
                // Reserved 64x64 icon slot (replace with real texture once icon asset is ready).
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(64.0, 64.0), egui::Sense::hover());
                let painter = ui.painter();
                painter.rect_filled(
                    rect,
                    egui::CornerRadius::same(12),
                    egui::Color32::from_rgb(56, 46, 38),
                );
                painter.rect_stroke(
                    rect,
                    egui::CornerRadius::same(12),
                    egui::Stroke::new(1.5, egui::Color32::from_rgb(205, 162, 108)),
                    egui::StrokeKind::Inside,
                );
                painter.text(
                    rect.center() - egui::vec2(0.0, 5.0),
                    egui::Align2::CENTER_CENTER,
                    "B",
                    egui::FontId::proportional(30.0),
                    egui::Color32::from_rgb(245, 214, 164),
                );
                painter.text(
                    rect.center() + egui::vec2(0.0, 18.0),
                    egui::Align2::CENTER_CENTER,
                    "ICON",
                    egui::FontId::proportional(9.0),
                    egui::Color32::from_rgb(175, 148, 118),
                );

                ui.add_space(10.0);

                ui.vertical(|ui| {
                    ui.label(
                        egui::RichText::new(APP_SHORT_NAME)
                            .strong()
                            .size(24.0)
                            .color(egui::Color32::from_rgb(245, 224, 190)),
                    );
                    ui.label(egui::RichText::new(APP_SUBTITLE).strong().size(13.5));
                    ui.add_space(2.0);
                    ui.weak(format!("Version {}", APP_VERSION));
                });
            });

            ui.add_space(8.0);
            ui.separator();
            ui.add_space(6.0);

            ui.label(
                "ローカル LLM（Strata / OpenAI 互換 API）と ComfyUI を橋渡しし、\
                 プロンプトのアイデア出し・管理・キュー実行・結果プレビューを\
                 1 画面で完結させる Windows ネイティブ GUI アプリです。",
            );

            ui.add_space(8.0);

            egui::Frame::group(ui.style())
                .inner_margin(egui::Margin::same(8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::Grid::new("about_info_grid")
                        .num_columns(2)
                        .spacing([12.0, 4.0])
                        .show(ui, |ui| {
                            ui.strong("名称由来");
                            ui.label("Bridge & Ideation Studio for ComfyUI");
                            ui.end_row();

                            ui.strong("技術構成");
                            ui.label("Rust / eframe + egui / SQLite / ComfyUI API & WS");
                            ui.end_row();

                            ui.strong("DB 保存先");
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(app.db_path.to_string_lossy().as_ref())
                                        .monospace()
                                        .size(11.0),
                                )
                                .wrap(),
                            );
                            ui.end_row();

                            ui.strong("キャッシュ");
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(
                                        ComfyPromptStudioApp::preview_cache_dir()
                                            .to_string_lossy()
                                            .as_ref(),
                                    )
                                    .monospace()
                                    .size(11.0),
                                )
                                .wrap(),
                            );
                            ui.end_row();
                        });
                });

            ui.add_space(10.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("閉じる").clicked() {
                    close_clicked = true;
                }
            });
        });

    app.about_open = open && !close_clicked;
}
