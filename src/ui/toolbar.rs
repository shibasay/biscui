use eframe::egui;

use crate::app::ComfyPromptStudioApp;

pub fn show_toolbar(app: &mut ComfyPromptStudioApp, ctx: &egui::Context) {
    egui::TopBottomPanel::top("top_toolbar")
        .exact_height(38.0)
        .show(ctx, |ui| {
            ui.horizontal_centered(|ui| {
                // ComfyUI connection indicator
                let (dot_color, conn_text) = if app.comfy_connected {
                    (egui::Color32::from_rgb(80, 210, 120), "ComfyUI: 接続中")
                } else {
                    (egui::Color32::from_rgb(230, 90, 90), "ComfyUI: 未接続")
                };
                ui.colored_label(dot_color, "●");
                ui.label(conn_text);

                if ui
                    .add_enabled(!app.comfy_busy, egui::Button::new("再接続/更新"))
                    .on_hover_text("ComfyUI への接続とワークフロー一覧・ノード定義を再取得します")
                    .clicked()
                {
                    app.refresh_comfy(ctx);
                }

                ui.separator();

                // Workflow dropdown
                ui.label("Workflow:");
                let selected_label = app
                    .selected_workflow_path
                    .as_deref()
                    .unwrap_or("（ワークフローを選択）");
                let mut newly_selected: Option<String> = None;
                egui::ComboBox::from_id_salt("toolbar_workflow_selector")
                    .width(260.0)
                    .selected_text(selected_label)
                    .show_ui(ui, |ui| {
                        if app.available_workflows.is_empty() {
                            ui.weak("ワークフローが見つかりません");
                        }
                        for wf in &app.available_workflows {
                            let is_sel =
                                app.selected_workflow_path.as_deref() == Some(wf.path.as_str());
                            if ui.selectable_label(is_sel, &wf.path).clicked() {
                                newly_selected = Some(wf.path.clone());
                            }
                        }
                    });
                if let Some(path) = newly_selected {
                    app.select_workflow(path, ctx);
                }

                // Right-aligned memory & settings controls
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("⚙ 設定").clicked() {
                        app.settings_draft = app.settings.clone();
                        app.settings_open = true;
                    }

                    if ui
                        .button("🧹 ComfyUI モデル解放")
                        .on_hover_text(
                            "ComfyUI の POST /free (unload_models=true, free_memory=true) を呼び出して VRAM を解放します",
                        )
                        .clicked()
                    {
                        app.free_comfy_memory(ctx);
                    }

                    let unload_label = format!(
                        "⏏ {} アンロード",
                        match app.settings.llm_engine {
                            crate::models::LlmEngineKind::Strata => "Strata",
                            crate::models::LlmEngineKind::Ollama => "Ollama",
                            crate::models::LlmEngineKind::LmStudio => "LM Studio",
                            crate::models::LlmEngineKind::LlamaServer => "llama-server",
                            _ => "LLM",
                        }
                    );
                    if ui
                        .button(unload_label)
                        .on_hover_text("ローカル LLM サーバのモデルをアンロードして VRAM / RAM を解放します")
                        .clicked()
                    {
                        app.unload_llm(ctx);
                    }
                });
            });
        });
}
