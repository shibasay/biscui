use eframe::egui;

pub struct ComfyPromptStudioApp;

impl ComfyPromptStudioApp {
    pub fn new(_cc: &eframe::CreationContext<'_>) -> Self {
        Self
    }
}

impl eframe::App for ComfyPromptStudioApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("ComfyUI Prompt Studio (Initializing...)");
        });
    }
}
