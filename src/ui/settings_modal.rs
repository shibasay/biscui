use eframe::egui;

use crate::app::ComfyPromptStudioApp;
use crate::models::LlmEngineKind;

pub fn show_settings_modal(app: &mut ComfyPromptStudioApp, ctx: &egui::Context) {
    let mut open = app.settings_open;
    let mut should_save = false;
    let mut should_cancel = false;
    let mut fetch_models = false;

    egui::Window::new("設定 — ComfyUI Prompt Studio")
        .open(&mut open)
        .resizable(true)
        .default_width(560.0)
        .min_width(480.0)
        .max_width(820.0)
        .show(ctx, |ui| {
            // Use fixed baseline TextEdit widths inside the window (never `ui.available_width()`)
            // to prevent egui's horizontal auto-growth feedback loop.
            let field_w = 360.0_f32;

            egui::ScrollArea::vertical()
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    // 1. ComfyUI settings
                    ui.heading("ComfyUI 接続設定");
                    egui::Grid::new("settings_comfy_grid")
                        .num_columns(2)
                        .spacing([8.0, 6.0])
                        .show(ui, |ui| {
                            ui.label("ComfyUI URL:");
                            ui.add(
                                egui::TextEdit::singleline(&mut app.settings_draft.comfy_base_url)
                                    .desired_width(field_w),
                            );
                            ui.end_row();

                            ui.label("入力フォルダ (任意):");
                            ui.add(
                                egui::TextEdit::singleline(
                                    &mut app.settings_draft.comfy_input_dir_hint,
                                )
                                .hint_text("例: F:\\ComfyUI\\input (ローカル直接参照用)")
                                .desired_width(field_w),
                            );
                            ui.end_row();

                            ui.label("出力フォルダ (任意):");
                            ui.add(
                                egui::TextEdit::singleline(
                                    &mut app.settings_draft.comfy_output_dir_hint,
                                )
                                .hint_text("例: F:\\ComfyUI\\output")
                                .desired_width(field_w),
                            );
                            ui.end_row();
                        });

                    ui.separator();

                    // 2. Local LLM (Strata / OpenAI-compatible) settings
                    ui.heading("ローカル LLM 設定 (OpenAI 互換 / Strata)");
                    egui::Grid::new("settings_llm_grid")
                        .num_columns(2)
                        .spacing([8.0, 6.0])
                        .show(ui, |ui| {
                            ui.label("Base URL:");
                            ui.add(
                                egui::TextEdit::singleline(&mut app.settings_draft.llm_base_url)
                                    .hint_text("http://127.0.0.1:8081/v1")
                                    .desired_width(field_w),
                            );
                            ui.end_row();

                            ui.label("API Key:");
                            ui.add(
                                egui::TextEdit::singleline(&mut app.settings_draft.llm_api_key)
                                    .hint_text("strata-local (不要なら空)")
                                    .desired_width(field_w),
                            );
                            ui.end_row();

                            ui.label("モデル ID:");
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut app.settings_draft.llm_model)
                                        .hint_text("空欄なら /v1/models の先頭を自動使用")
                                        .desired_width(field_w - 108.0),
                                );
                                if ui.button("モデル一覧取得").clicked() {
                                    fetch_models = true;
                                }
                            });
                            ui.end_row();
                        });

                    if !app.available_llm_models.is_empty() {
                        ui.horizontal_wrapped(|ui| {
                            ui.small("検出済み:");
                            for m in &app.available_llm_models {
                                if ui.small_button(m).clicked() {
                                    app.settings_draft.llm_model = m.clone();
                                }
                            }
                        });
                    }

                    ui.separator();

                    // 3. Unload engine & VRAM coordination
                    ui.heading("モデルアンロード & VRAM 調停");
                    ui.horizontal(|ui| {
                        ui.label("LLM エンジン種別:");
                        egui::ComboBox::from_id_salt("settings_llm_engine")
                            .width(240.0)
                            .selected_text(app.settings_draft.llm_engine.display_name())
                            .show_ui(ui, |ui| {
                                for kind in LlmEngineKind::ALL {
                                    ui.selectable_value(
                                        &mut app.settings_draft.llm_engine,
                                        kind.clone(),
                                        kind.display_name(),
                                    );
                                }
                            });
                    });

                    match app.settings_draft.llm_engine {
                        LlmEngineKind::Strata => {
                            ui.weak("Strata: POST {origin}/unload?wait=1（404 時は /v1/unload?wait=1 へフォールバック）");
                        }
                        LlmEngineKind::Ollama => {
                            ui.weak("Ollama: POST {origin}/api/generate {\"model\": ..., \"keep_alive\": 0}");
                        }
                        LlmEngineKind::LmStudio => {
                            ui.weak("LM Studio: POST {origin}/api/v1/models/unload");
                        }
                        LlmEngineKind::LlamaServer => {
                            ui.weak("llama-server: POST {origin}/models/unload");
                        }
                        LlmEngineKind::CustomHttp => {
                            egui::Grid::new("settings_custom_http_grid")
                                .num_columns(2)
                                .spacing([8.0, 6.0])
                                .show(ui, |ui| {
                                    ui.label("Method / URL:");
                                    ui.horizontal(|ui| {
                                        ui.add(
                                            egui::TextEdit::singleline(
                                                &mut app.settings_draft.custom_unload_method,
                                            )
                                            .desired_width(64.0),
                                        );
                                        ui.add(
                                            egui::TextEdit::singleline(
                                                &mut app.settings_draft.custom_unload_url,
                                            )
                                            .desired_width(field_w - 72.0),
                                        );
                                    });
                                    ui.end_row();

                                    ui.label("Body:");
                                    ui.add(
                                        egui::TextEdit::singleline(
                                            &mut app.settings_draft.custom_unload_body,
                                        )
                                        .desired_width(field_w),
                                    );
                                    ui.end_row();
                                });
                        }
                        LlmEngineKind::CustomCommand => {
                            ui.horizontal(|ui| {
                                ui.label("コマンド:");
                                ui.add(
                                    egui::TextEdit::singleline(
                                        &mut app.settings_draft.custom_unload_command,
                                    )
                                    .hint_text("例: lms unload --all")
                                    .desired_width(field_w),
                                );
                            });
                        }
                    }

                    ui.add_space(4.0);
                    ui.checkbox(
                        &mut app.settings_draft.auto_unload_llm_before_comfy,
                        "ComfyUI 実行前に LLM を自動アンロードする（メモリ節約・推奨）",
                    );
                    ui.checkbox(
                        &mut app.settings_draft.auto_free_comfy_before_llm,
                        "LLM 会話送信前に ComfyUI モデルを自動解放 (/free) する",
                    );
                    ui.checkbox(
                        &mut app.settings_draft.show_reasoning_content,
                        "LLM の思考過程 (reasoning_content) を既定で展開表示する",
                    );

                    ui.separator();

                    ui.heading("一時プレビューキャッシュ");
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(format!(
                                "保存先: {}",
                                ComfyPromptStudioApp::preview_cache_dir().display()
                            ))
                            .small()
                            .color(egui::Color32::from_gray(165)),
                        )
                        .wrap(),
                    );
                    ui.horizontal(|ui| {
                        ui.label(format!(
                            "現在: {} 件 ({:.1} MB)",
                            app.preview_cache_files,
                            app.preview_cache_bytes as f64 / (1024.0 * 1024.0)
                        ));
                        if ui
                            .add_enabled(
                                app.preview_cache_files > 0,
                                egui::Button::new("🗑 キャッシュを削除"),
                            )
                            .clicked()
                        {
                            app.clear_preview_cache();
                        }
                    });

                    ui.separator();

                    ui.horizontal(|ui| {
                        if ui.button("保存").clicked() {
                            should_save = true;
                        }
                        if ui.button("キャンセル").clicked() {
                            should_cancel = true;
                        }
                    });
                });
        });

    if fetch_models {
        app.refresh_llm_models(ctx);
    }
    if should_save {
        app.settings = app.settings_draft.clone();
        if let Err(e) = app.db.save_settings(&app.settings) {
            app.set_error(format!("設定の保存に失敗: {}", e));
        } else {
            app.set_info("設定を保存しました。");
            app.refresh_comfy(ctx);
        }
        app.settings_open = false;
    } else if should_cancel || !open {
        app.settings_open = false;
    }
}
