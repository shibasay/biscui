use eframe::egui;

use crate::app::ComfyPromptStudioApp;
use crate::llm::parser::extract_prompt_blocks;
use crate::models::{ChatRole, SYSTEM_PROMPT_PRESETS};
use crate::ui::ime::chat_composer_id;

pub fn show_chat_panel(app: &mut ComfyPromptStudioApp, ctx: &egui::Context, ui: &mut egui::Ui) {
    // Header row
    ui.horizontal(|ui| {
        ui.heading("LLM プロンプト相談 (Strata)");
        let model_label = if app.settings.llm_model.is_empty() {
            "モデル: 自動検出".to_string()
        } else {
            format!("モデル: {}", app.settings.llm_model)
        };
        ui.weak(model_label);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .small_button("会話リセット")
                .on_hover_text("現在のワークフローのチャット履歴をクリアします")
                .clicked()
            {
                app.clear_chat_history();
            }
        });
    });

    // System Prompt & Vision Toggle
    if let Some(ref mut wf) = app.current_workflow {
        let mut wf_dirty = false;

        egui::CollapsingHeader::new("モデル作法 (System Prompt)")
            .default_open(false)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.small("プリセット:");
                    for preset in SYSTEM_PROMPT_PRESETS {
                        if ui.small_button(preset.name).clicked() {
                            wf.system_prompt = preset.prompt.to_string();
                            wf_dirty = true;
                        }
                    }
                });
                let resp = ui.add(
                    egui::TextEdit::multiline(&mut wf.system_prompt)
                        .desired_rows(5)
                        .desired_width(f32::INFINITY),
                );
                if resp.changed() {
                    wf_dirty = true;
                }
            });

        let selected_images: Vec<String> = app
            .ref_image_slots
            .iter()
            .filter(|s| !s.bypassed && s.include_in_llm && s.raw.is_some())
            .map(|s| s.filename.clone())
            .collect();

        ui.horizontal(|ui| {
            if ui
                .checkbox(&mut wf.send_image_to_llm, "参照画像を LLM へ送信 (Vision)")
                .on_hover_text("ON にすると、左ペインで「LLM送信」にチェックされた参照画像（複数可）を Strata 上の VLM へ添付します")
                .changed()
            {
                wf_dirty = true;
            }
            if wf.send_image_to_llm {
                if !selected_images.is_empty() {
                    ui.colored_label(
                        egui::Color32::from_rgb(130, 210, 160),
                        format!("[添付対象: {}枚]", selected_images.len()),
                    );
                } else {
                    ui.weak("（読込済みの参照画像がないためテキストのみ送信されます）");
                }
            }
        });

        if wf_dirty {
            app.persist_current_workflow();
        }
    } else {
        ui.weak("上部ツールバーから ComfyUI のワークフローを選択すると、ワークフローごとのモデル作法と会話履歴が使えます。");
    }

    ui.separator();

    // Reserve space for the bottom composer box
    let composer_height = 108.0;
    let chat_area_height = (ui.available_height() - composer_height).max(120.0);

    let mut apply_to_right = None;

    egui::ScrollArea::vertical()
        .id_salt("center_chat_scroll")
        .max_height(chat_area_height)
        .stick_to_bottom(true)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if app.chat_messages.is_empty() && !app.streaming_active {
                ui.add_space(16.0);
                ui.vertical_centered(|ui| {
                    ui.weak("日本語でアイデアや修正指示を入力してください。");
                    ui.weak("例: 「夕暮れの海辺で髪が風になびくアニメ風シーンにしたい」「カメラをゆっくりズームインに」");
                });
            }

            let show_reasoning_default = app.settings.show_reasoning_content;
            for msg in &app.chat_messages {
                let is_user = msg.role == ChatRole::User;
                let fill = if is_user {
                    egui::Color32::from_rgb(38, 52, 72)
                } else {
                    egui::Color32::from_rgb(42, 42, 48)
                };

                egui::Frame::NONE
                    .fill(fill)
                    .corner_radius(egui::CornerRadius::same(6))
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            if is_user {
                                ui.strong("あなた");
                                if msg.included_image {
                                    ui.colored_label(
                                        egui::Color32::from_rgb(130, 210, 160),
                                        "[画像添付]",
                                    );
                                }
                            } else {
                                ui.strong("Strata LLM");
                            }
                        });

                        if !is_user && !msg.reasoning_content.trim().is_empty() {
                            egui::CollapsingHeader::new("思考過程 (reasoning)")
                                .id_salt(format!("reasoning_{}", msg.id))
                                .default_open(show_reasoning_default)
                                .show(ui, |ui| {
                                    ui.label(
                                        egui::RichText::new(&msg.reasoning_content)
                                            .small()
                                            .color(egui::Color32::from_gray(165)),
                                    );
                                });
                        }

                        ui.add(egui::Label::new(&msg.content).wrap().selectable(true));

                        if !is_user {
                            let extracted = extract_prompt_blocks(&msg.content);
                            if !extracted.is_empty() {
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    if ui
                                        .button("→ 右のプロンプト欄へ適用")
                                        .on_hover_text("抽出された英語プロンプトを右ペインの編集欄へコピーします")
                                        .clicked()
                                    {
                                        apply_to_right = Some(extracted.clone());
                                    }
                                    if extracted.positive.is_some() {
                                        ui.weak("Positive 検出");
                                    }
                                    if extracted.negative.is_some() {
                                        ui.weak("+ Negative 検出");
                                    }
                                });
                            }
                        }
                    });
                ui.add_space(6.0);
            }

            // Streaming in-progress bubble
            if app.streaming_active {
                egui::Frame::NONE
                    .fill(egui::Color32::from_rgb(44, 48, 56))
                    .corner_radius(egui::CornerRadius::same(6))
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.strong("Strata LLM (生成中...)");
                        });
                        if !app.streaming_reasoning.is_empty() {
                            egui::CollapsingHeader::new("思考過程 (ストリーミング中)")
                                .id_salt("streaming_reasoning_hdr")
                                .default_open(app.settings.show_reasoning_content)
                                .show(ui, |ui| {
                                    ui.label(
                                        egui::RichText::new(&app.streaming_reasoning)
                                            .small()
                                            .color(egui::Color32::from_gray(165)),
                                    );
                                });
                        }
                        if !app.streaming_content.is_empty() {
                            ui.add(
                                egui::Label::new(&app.streaming_content)
                                    .wrap()
                                    .selectable(true),
                            );
                        }
                    });
            }
        });

    if let Some(extracted) = apply_to_right {
        app.apply_extracted_prompts(&extracted);
    }

    ui.separator();

    // Bottom composer
    let mut trigger_send = false;
    let input_resp = ui.add(
        egui::TextEdit::multiline(&mut app.chat_input)
            .id(chat_composer_id())
            .hint_text("日本語でプロンプトのアイデア出し・ブラッシュアップ指示を入力 (Ctrl+Enter で送信)...")
            .desired_rows(3)
            .desired_width(f32::INFINITY),
    );
    if input_resp.has_focus()
        && !app.ime_guard.is_composing()
        && ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::Enter))
    {
        trigger_send = true;
    }

    ui.horizontal(|ui| {
        if app.streaming_active {
            if ui.button("■ 生成停止").clicked() {
                app.stop_llm_stream();
            }
        } else {
            let can_send = !app.chat_input.trim().is_empty() && app.current_workflow.is_some();
            if ui
                .add_enabled(can_send, egui::Button::new("送信 (Ctrl+Enter)"))
                .clicked()
            {
                trigger_send = true;
            }
        }
        if app.settings.auto_free_comfy_before_llm {
            ui.weak("送信前に ComfyUI を自動解放");
        }
    });

    if trigger_send {
        app.send_llm_message(ctx);
    }
}
