use eframe::egui;

use crate::app::ComfyPromptStudioApp;

pub fn show_toolbar(app: &mut ComfyPromptStudioApp, ui: &mut egui::Ui) {
    let ctx = ui.ctx().clone();
    egui::Panel::top("top_toolbar")
        .exact_size(38.0)
        .show_inside(ui, |ui| {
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
                    app.refresh_comfy(&ctx);
                }

                ui.separator();

                // Workflow dropdown (favorites pinned at top) + favorite controls
                ui.label(format!("Workflow ({}):", app.available_workflows.len()));
                let selected_label = match app.selected_workflow_path.as_deref() {
                    Some(p) => {
                        if app.favorite_workflows.contains(p) {
                            format!("★ {}", p)
                        } else {
                            p.to_string()
                        }
                    }
                    None => "（ワークフローを選択）".to_string(),
                };

                // Build sorted list: favorites first, then alphabetical.
                let mut entries: Vec<(bool, String)> = app
                    .available_workflows
                    .iter()
                    .map(|wf| (app.favorite_workflows.contains(&wf.path), wf.path.clone()))
                    .filter(|(is_fav, _)| !app.workflow_favorites_only || *is_fav)
                    .collect();
                entries.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

                let mut newly_selected: Option<String> = None;
                egui::ComboBox::from_id_salt("toolbar_workflow_selector")
                    .width(260.0)
                    .height(460.0)
                    .truncate()
                    .selected_text(selected_label)
                    .show_ui(ui, |ui| {
                        if entries.is_empty() {
                            if app.workflow_favorites_only {
                                ui.weak("お気に入り登録済みのワークフローがありません");
                            } else {
                                ui.weak("ワークフローが見つかりません");
                            }
                        }
                        for (is_fav, path) in &entries {
                            let is_sel =
                                app.selected_workflow_path.as_deref() == Some(path.as_str());
                            let label = if *is_fav {
                                format!("★ {}", path)
                            } else {
                                format!("   {}", path)
                            };
                            if ui.selectable_label(is_sel, label).clicked() {
                                newly_selected = Some(path.clone());
                            }
                        }
                    });
                if let Some(path) = newly_selected {
                    app.select_workflow(path, &ctx);
                }

                // Favorite toggle for currently selected workflow
                if let Some(cur_path) = app.selected_workflow_path.clone() {
                    let is_fav = app.favorite_workflows.contains(&cur_path);
                    let star_text = if is_fav {
                        egui::RichText::new("★").color(egui::Color32::from_rgb(245, 200, 66))
                    } else {
                        egui::RichText::new("☆")
                    };
                    if ui
                        .button(star_text)
                        .on_hover_text(if is_fav {
                            "このワークフローのお気に入りを解除"
                        } else {
                            "このワークフローをお気に入りに登録"
                        })
                        .clicked()
                    {
                        app.toggle_workflow_favorite(&cur_path);
                    }
                }

                // Favorites-only filter toggle
                let fav_filter_text = if app.workflow_favorites_only {
                    egui::RichText::new("★のみ").color(egui::Color32::from_rgb(245, 200, 66))
                } else {
                    egui::RichText::new("☆全件")
                };
                if ui
                    .selectable_label(app.workflow_favorites_only, fav_filter_text)
                    .on_hover_text("ワークフロー一覧をお気に入りのみに絞り込みます")
                    .clicked()
                {
                    app.workflow_favorites_only = !app.workflow_favorites_only;
                }

                // Right-aligned memory, settings & about controls
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .button("ℹ About")
                        .on_hover_text("BISCUI - Bridge & Ideation Studio for ComfyUI について")
                        .clicked()
                    {
                        app.about_open = true;
                    }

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
                        app.free_comfy_memory(&ctx);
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
                        .on_hover_text(
                            "ローカル LLM サーバのモデルをアンロードして VRAM / RAM を解放します",
                        )
                        .clicked()
                    {
                        app.unload_llm(&ctx);
                    }
                });
            });
        });
}
