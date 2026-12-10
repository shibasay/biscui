pub mod about_modal;
pub mod chat_panel;
pub mod ime;
pub mod left_panel;
pub mod right_panel;
pub mod settings_modal;
pub mod toolbar;

use eframe::egui;

/// Draw an image texture fitted cleanly inside `max_size` while preserving aspect ratio.
pub fn draw_fitted_texture(
    ui: &mut egui::Ui,
    texture: &egui::TextureHandle,
    max_size: egui::Vec2,
) {
    let tex_size = texture.size_vec2();
    if tex_size.x <= 0.0 || tex_size.y <= 0.0 || max_size.x <= 0.0 || max_size.y <= 0.0 {
        return;
    }
    let scale = (max_size.x / tex_size.x).min(max_size.y / tex_size.y).min(1.0);
    let draw_size = tex_size * scale;
    ui.vertical_centered(|ui| {
        ui.image((texture.id(), draw_size));
    });
}
