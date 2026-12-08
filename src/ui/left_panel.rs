use eframe::egui;

use crate::app::{prompt_slot_key, ComfyPromptStudioApp};
use crate::models::{PromptSlotRole, TargetPromptNode};
use crate::ui::draw_fitted_texture;

pub fn show_left_panel(app: &mut ComfyPromptStudioApp, ctx: &egui::Context, ui: &mut egui::Ui) {
    egui::ScrollArea::vertical()
        .id_salt("left_panel_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            // ================================================================
            // 1. Reference Image Preview (LoadImage node)
            // ================================================================
            ui.heading("参照画像 (入力ノード)");

            let mut image_node_changed: Option<(String, String)> = None;
            let image_nodes = app
                .current_inspection
                .as_ref()
                .map(|i| i.image_nodes.clone())
                .unwrap_or_default();

            if image_nodes.is_empty() {
                ui.weak("画像入力ノードなし（またはワークフロー未選択）");
            } else {
                let current_id = app
                    .current_workflow
                    .as_ref()
                    .and_then(|w| w.target_image_node_id.clone());
                let selected_text = current_id
                    .as_deref()
                    .and_then(|id| image_nodes.iter().find(|n| n.node_id == id))
                    .map(|n| format!("{} (Node {})", n.title, n.node_id))
                    .unwrap_or_else(|| "ノードを選択".to_string());

                ui.horizontal(|ui| {
                    egui::ComboBox::from_id_salt("left_image_node_select")
                        .width(ui.available_width() - 56.0)
                        .selected_text(selected_text)
                        .show_ui(ui, |ui| {
                            for n in &image_nodes {
                                let label =
                                    format!("{} (Node {}): {}", n.title, n.node_id, n.current_filename);
                                let sel = current_id.as_deref() == Some(n.node_id.as_str());
                                if ui.selectable_label(sel, label).clicked() {
                                    image_node_changed =
                                        Some((n.node_id.clone(), n.current_filename.clone()));
                                }
                            }
                        });
                    if ui.small_button("再読込").clicked() {
                        if let Some(id) = current_id.as_deref() {
                            if let Some(n) = image_nodes.iter().find(|n| n.node_id == id) {
                                image_node_changed =
                                    Some((n.node_id.clone(), n.current_filename.clone()));
                            }
                        }
                    }
                });

                if let Some((node_id, filename)) = image_node_changed {
                    if let Some(ref mut wf) = app.current_workflow {
                        wf.target_image_node_id = Some(node_id);
                    }
                    app.persist_current_workflow();
                    app.load_reference_image(filename, ctx);
                }

                if app.ref_image_loading {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("参照画像を取得中...");
                    });
                } else if let Some(tex) = app.ref_image_player.update_and_texture(ctx) {
                    let avail_w = ui.available_width().max(120.0);
                    let max_size = egui::vec2(avail_w, 220.0);
                    draw_fitted_texture(ui, tex, max_size);
                    let size = tex.size();
                    ui.weak(format!(
                        "{} ({}x{})",
                        app.ref_image_filename, size[0], size[1]
                    ));
                } else if !app.ref_image_filename.is_empty() {
                    ui.weak(format!("画像未表示: {}", app.ref_image_filename));
                }
            }

            ui.separator();

            // ================================================================
            // 2. Target Prompt Nodes & Fallback API JSON Configuration
            // ================================================================
            egui::CollapsingHeader::new("対象ノード & API 変換設定")
                .default_open(false)
                .show(ui, |ui| {
                    let prompt_nodes = app
                        .current_inspection
                        .as_ref()
                        .map(|i| i.prompt_nodes.clone())
                        .unwrap_or_default();

                    if prompt_nodes.is_empty() {
                        ui.weak("テキスト入力ノード候補が見つかりませんでした。");
                    } else {
                        ui.small("右ペインで編集・注入するノードを選択:");
                        let mut changed = false;

                        for candidate in &prompt_nodes {
                            let key = prompt_slot_key(&candidate.node_id, &candidate.field_name);
                            let existing_idx = app.current_workflow.as_ref().and_then(|wf| {
                                wf.target_prompt_nodes.iter().position(|t| {
                                    t.node_id == candidate.node_id
                                        && t.field_name == candidate.field_name
                                })
                            });
                            let mut enabled = existing_idx.is_some();

                            ui.horizontal(|ui| {
                                let cb_label = format!(
                                    "{} (Node {}.{})",
                                    candidate.title, candidate.node_id, candidate.field_name
                                );
                                if ui.checkbox(&mut enabled, cb_label).changed() {
                                    if let Some(ref mut wf) = app.current_workflow {
                                        if enabled {
                                            wf.target_prompt_nodes.push(TargetPromptNode {
                                                node_id: candidate.node_id.clone(),
                                                field_name: candidate.field_name.clone(),
                                                label: format!(
                                                    "{} (Node {})",
                                                    candidate.title, candidate.node_id
                                                ),
                                                role: candidate.suggested_role,
                                            });
                                            app.current_prompt_values
                                                .entry(key.clone())
                                                .or_insert_with(|| candidate.current_text.clone());
                                        } else if let Some(idx) = existing_idx {
                                            wf.target_prompt_nodes.remove(idx);
                                        }
                                        changed = true;
                                    }
                                }

                                if let Some(idx) = existing_idx {
                                    if let Some(ref mut wf) = app.current_workflow {
                                        if let Some(slot) = wf.target_prompt_nodes.get_mut(idx) {
                                            let prev_role = slot.role;
                                            egui::ComboBox::from_id_salt(format!(
                                                "role_{}_{}",
                                                candidate.node_id, candidate.field_name
                                            ))
                                            .width(78.0)
                                            .selected_text(slot.role.label())
                                            .show_ui(ui, |ui| {
                                                ui.selectable_value(
                                                    &mut slot.role,
                                                    PromptSlotRole::Positive,
                                                    "Positive",
                                                );
                                                ui.selectable_value(
                                                    &mut slot.role,
                                                    PromptSlotRole::Negative,
                                                    "Negative",
                                                );
                                                ui.selectable_value(
                                                    &mut slot.role,
                                                    PromptSlotRole::Other,
                                                    "Other",
                                                );
                                            });
                                            if slot.role != prev_role {
                                                changed = true;
                                            }
                                        }
                                    }
                                }
                            });
                        }

                        if changed {
                            app.persist_current_workflow();
                        }
                    }

                    ui.add_space(6.0);
                    ui.label("API 変換フォールバック:");
                    let has_fallback = app
                        .current_workflow
                        .as_ref()
                        .and_then(|w| w.fallback_api_json.as_ref())
                        .is_some();
                    if has_fallback {
                        ui.colored_label(
                            egui::Color32::from_rgb(130, 210, 160),
                            "紐付け済み API JSON を使用中",
                        );
                        if ui.small_button("フォールバック解除（自動変換に戻す）").clicked() {
                            if let Some(ref mut wf) = app.current_workflow {
                                wf.fallback_api_json = None;
                            }
                            app.persist_current_workflow();
                            app.set_info("自動 UI->API 変換に戻しました。");
                        }
                    } else {
                        ui.weak("標準: /object_info による自動 UI→API 変換");
                    }
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .small_button("API JSON ファイル読込")
                            .on_hover_text("ComfyUI の Export (API) で保存した JSON をこのワークフローに紐付けます")
                            .clicked()
                        {
                            app.import_fallback_api_from_file();
                        }
                        if ui
                            .small_button("直近履歴から API 取得")
                            .on_hover_text("ComfyUI Web UI で直前に実行した /history から変換済み API グラフを取り込みます")
                            .clicked()
                        {
                            app.import_fallback_api_from_history(ctx);
                        }
                    });
                });

            ui.separator();

            // ================================================================
            // 3. Saved Prompts Library (SQLite per workflow)
            // ================================================================
            ui.heading("保存済みプロンプト (DB)");
            if app.current_workflow.is_none() {
                ui.weak("ワークフローを選択すると、そのワークフロー専用の保存済みプロンプトが表示されます。");
                return;
            }

            let mut filter_changed = false;
            ui.horizontal(|ui| {
                let search = ui.add(
                    egui::TextEdit::singleline(&mut app.prompt_search_query)
                        .hint_text("検索 (タイトル・メモ・タグ・英語)...")
                        .desired_width(ui.available_width() - 42.0),
                );
                if search.changed() {
                    filter_changed = true;
                }
                let fav_label = if app.prompt_favorites_only { "★" } else { "☆" };
                if ui
                    .selectable_label(app.prompt_favorites_only, fav_label)
                    .on_hover_text("お気に入りのみ表示")
                    .clicked()
                {
                    app.prompt_favorites_only = !app.prompt_favorites_only;
                    filter_changed = true;
                }
            });
            if filter_changed {
                app.reload_saved_prompts();
            }

            ui.add_space(4.0);

            if app.saved_prompts.is_empty() {
                ui.weak("保存済みプロンプトはありません。右ペインの「DB に保存」から登録できます。");
            } else {
                let items = app.saved_prompts.clone();
                let mut load_item = None;
                let mut toggle_fav_id = None;
                let mut delete_id = None;

                for item in &items {
                    egui::Frame::group(ui.style())
                        .inner_margin(egui::Margin::same(6))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                let star = if item.is_favorite { "★" } else { "☆" };
                                if ui.small_button(star).clicked() {
                                    toggle_fav_id = Some(item.id);
                                }
                                ui.strong(&item.title);
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui
                                            .small_button("削除")
                                            .on_hover_text("このプロンプトを DB から削除")
                                            .clicked()
                                        {
                                            delete_id = Some(item.id);
                                        }
                                        if ui
                                            .small_button("読込")
                                            .on_hover_text("右ペインのプロンプト欄へ適用")
                                            .clicked()
                                        {
                                            load_item = Some(item.clone());
                                        }
                                    },
                                );
                            });

                            if !item.memo_ja.is_empty() {
                                ui.small(&item.memo_ja);
                            }
                            if !item.tags.is_empty() {
                                ui.weak(format!("タグ: {}", item.tags.join(", ")));
                            }
                            if let Some((_, first_text)) = item.prompts.iter().next() {
                                let preview: String = first_text.chars().take(90).collect();
                                let suffix = if first_text.chars().count() > 90 {
                                    "..."
                                } else {
                                    ""
                                };
                                ui.label(
                                    egui::RichText::new(format!("{}{}", preview, suffix))
                                        .small()
                                        .color(egui::Color32::from_gray(175)),
                                );
                            }
                        });
                    ui.add_space(4.0);
                }

                if let Some(item) = load_item {
                    app.load_saved_prompt(&item);
                }
                if let Some(id) = toggle_fav_id {
                    let _ = app.db.toggle_prompt_favorite(id);
                    app.reload_saved_prompts();
                }
                if let Some(id) = delete_id {
                    let _ = app.db.delete_saved_prompt(id);
                    app.reload_saved_prompts();
                    app.set_info("保存済みプロンプトを削除しました。");
                }
            }
        });
}
