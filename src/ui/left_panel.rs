use std::collections::{HashMap, HashSet};

use eframe::egui;

use crate::app::{prompt_slot_key, ComfyPromptStudioApp};
use crate::comfy::types::WorkflowNodeSummary;
use crate::models::{PromptSlotRole, TargetPromptNode};

pub fn show_left_panel(app: &mut ComfyPromptStudioApp, ctx: &egui::Context, ui: &mut egui::Ui) {
    // Capture a stable inner width BEFORE entering ScrollArea / Group frames so inner widgets
    // can never feedback-expand the SidePanel width.
    let panel_inner_w = (ui.available_width() - 18.0).max(200.0);

    egui::ScrollArea::vertical()
        .id_salt("left_panel_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_max_width(panel_inner_w);
            // ================================================================
            // 1. Reference Images Preview (Multiple nodes, connections, file list)
            // ================================================================
            ui.horizontal(|ui| {
                ui.heading(format!("参照画像 ({})", app.ref_image_slots.len()));
                if !app.ref_image_slots.is_empty() {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .small_button("全再読込")
                            .on_hover_text("すべての画像入力ノードの参照画像を再読み込みします")
                            .clicked()
                        {
                            let list: Vec<(String, String, String)> = app
                                .ref_image_slots
                                .iter()
                                .map(|s| {
                                    (s.node_id.clone(), s.filename.clone(), s.folder_type.clone())
                                })
                                .collect();
                            for (nid, fname, ftype) in list {
                                app.load_reference_image_slot(nid, fname, ftype, ctx);
                            }
                        }
                    });
                }
            });

            if app.ref_image_slots.is_empty() {
                ui.weak("画像入力ノードなし（またはワークフロー未選択）");
            } else {
                let mut reload_req: Option<(String, String, String)> = None;
                let mut select_list_req: Option<(String, String, String)> = None;
                let mut pick_file_req: Option<String> = None;
                let mut zoom_req: Option<String> = None;

                let slot_count = app.ref_image_slots.len();
                let thumb_max_h: f32 = if slot_count == 1 { 190.0 } else { 135.0 };
                let card_content_w = (panel_inner_w - 18.0).max(160.0);

                for slot in &mut app.ref_image_slots {
                    egui::Frame::group(ui.style())
                        .inner_margin(egui::Margin::same(6))
                        .show(ui, |ui| {
                            ui.set_max_width(card_content_w);
                            ui.horizontal(|ui| {
                                ui.strong(format!("{} (#{})", slot.title, slot.node_id));
                                if slot.selected_from_comfy_list {
                                    ui.colored_label(
                                        egui::Color32::from_rgb(130, 210, 160),
                                        "[実行反映]",
                                    )
                                    .on_hover_text(
                                        "このアプリで選択した画像を ComfyUI 実行時に上書き適用します",
                                    );
                                }
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.checkbox(&mut slot.include_in_llm, "LLM送信")
                                            .on_hover_text(
                                                "中央ペインの Vision ON 時にこの画像を LLM へ添付します",
                                            );
                                    },
                                );
                            });

                            // Downstream connection ports (wrapped so long names never expand panel)
                            if !slot.downstream_connections.is_empty() {
                                let conn_text = slot
                                    .downstream_connections
                                    .iter()
                                    .map(|c| {
                                        format!(
                                            "{} (#{}) . {}",
                                            c.target_title, c.target_node_id, c.target_input_name
                                        )
                                    })
                                    .collect::<Vec<_>>()
                                    .join(" / ");
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(format!("接続先: → {}", conn_text))
                                            .small()
                                            .color(egui::Color32::from_rgb(120, 200, 245)),
                                    )
                                    .wrap(),
                                );
                            } else {
                                ui.label(
                                    egui::RichText::new("接続先: （未接続またはバイパス中）")
                                        .small()
                                        .color(egui::Color32::from_gray(145)),
                                );
                            }

                            // Compute filtered candidate list for prev/next navigation & dropdown
                            let filter_q = slot.file_filter.trim().to_lowercase();
                            let filtered_files: Vec<String> = if filter_q.is_empty() {
                                slot.available_files.clone()
                            } else {
                                slot.available_files
                                    .iter()
                                    .filter(|f| f.to_lowercase().contains(&filter_q))
                                    .cloned()
                                    .collect()
                            };
                            let cur_pos = filtered_files.iter().position(|f| f == &slot.filename);
                            let can_cycle = !filtered_files.is_empty()
                                && (filtered_files.len() > 1 || cur_pos.is_none());

                            // Fixed-bounds image preview row with left/right prev/next buttons.
                            // (Never use `horizontal_centered` inside a vertical ScrollArea!)
                            let nav_btn_w = 24.0_f32;
                            let show_nav = !slot.available_files.is_empty();
                            let center_w = if show_nav {
                                (card_content_w - nav_btn_w * 2.0 - 20.0).max(80.0)
                            } else {
                                card_content_w
                            };

                            // Pre-fetch texture and compute exact fitted height so the row is compact.
                            let tex_info: Option<(egui::TextureId, [usize; 2], egui::Vec2)> =
                                if slot.loading {
                                    None
                                } else {
                                    slot.player.update_and_texture(ctx).map(|tex| {
                                        let sz = tex.size();
                                        let ts = tex.size_vec2();
                                        let scale = (center_w / ts.x.max(1.0))
                                            .min(thumb_max_h / ts.y.max(1.0))
                                            .min(1.0);
                                        (tex.id(), sz, ts * scale)
                                    })
                                };

                            let row_h = tex_info
                                .map(|(_, _, draw_sz)| draw_sz.y.clamp(56.0, thumb_max_h))
                                .unwrap_or(56.0);
                            let btn_h = row_h.clamp(36.0, 56.0);

                            ui.allocate_ui_with_layout(
                                egui::vec2(card_content_w, row_h),
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    if show_nav {
                                        if ui
                                            .add_enabled(
                                                can_cycle,
                                                egui::Button::new("◀")
                                                    .min_size(egui::vec2(nav_btn_w, btn_h)),
                                            )
                                            .on_hover_text("前の画像へ切替 (フィルタ対象内)")
                                            .clicked()
                                        {
                                            let len = filtered_files.len();
                                            let prev_idx = match cur_pos {
                                                Some(i) => (i + len - 1) % len,
                                                None => len - 1,
                                            };
                                            select_list_req = Some((
                                                slot.node_id.clone(),
                                                filtered_files[prev_idx].clone(),
                                                slot.folder_type.clone(),
                                            ));
                                        }
                                    }

                                    ui.allocate_ui_with_layout(
                                        egui::vec2(center_w, row_h),
                                        egui::Layout::centered_and_justified(
                                            egui::Direction::TopDown,
                                        ),
                                        |ui| {
                                            if slot.loading {
                                                ui.horizontal(|ui| {
                                                    ui.spinner();
                                                    ui.label("読込中...");
                                                });
                                            } else if let Some((tex_id, _sz, draw_sz)) = tex_info {
                                                ui.image((tex_id, draw_sz));
                                            } else if let Some(ref err) = slot.error {
                                                ui.add(
                                                    egui::Label::new(
                                                        egui::RichText::new(format!(
                                                            "読込失敗: {}",
                                                            err
                                                        ))
                                                        .small()
                                                        .color(egui::Color32::from_rgb(
                                                            235, 110, 110,
                                                        )),
                                                    )
                                                    .wrap(),
                                                );
                                            } else {
                                                ui.weak("画像未設定");
                                            }
                                        },
                                    );

                                    if show_nav {
                                        if ui
                                            .add_enabled(
                                                can_cycle,
                                                egui::Button::new("▶")
                                                    .min_size(egui::vec2(nav_btn_w, btn_h)),
                                            )
                                            .on_hover_text("次の画像へ切替 (フィルタ対象内)")
                                            .clicked()
                                        {
                                            let len = filtered_files.len();
                                            let next_idx = match cur_pos {
                                                Some(i) => (i + 1) % len,
                                                None => 0,
                                            };
                                            select_list_req = Some((
                                                slot.node_id.clone(),
                                                filtered_files[next_idx].clone(),
                                                slot.folder_type.clone(),
                                            ));
                                        }
                                    }
                                },
                            );

                            // Metadata & zoom row
                            if let Some((_, size, _)) = tex_info {
                                ui.horizontal(|ui| {
                                    let pos_str = match cur_pos {
                                        Some(i) => format!("[{}/{}] ", i + 1, filtered_files.len()),
                                        None => String::new(),
                                    };
                                    ui.weak(format!(
                                        "{}{}x{} [{}]",
                                        pos_str, size[0], size[1], slot.source_desc
                                    ));
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui.small_button("拡大").clicked() {
                                                zoom_req = Some(slot.node_id.clone());
                                            }
                                        },
                                    );
                                });
                            }

                            // Always-visible filter box + filtered candidate dropdown (from `/object_info`)
                            if !slot.available_files.is_empty() {
                                let box_w = (card_content_w - 4.0).max(140.0);
                                ui.horizontal(|ui| {
                                    let count_text = if filter_q.is_empty() {
                                        format!("{}件", filtered_files.len())
                                    } else {
                                        format!("{}/{}件", filtered_files.len(), slot.available_files.len())
                                    };
                                    let clear_w = if slot.file_filter.is_empty() { 0.0 } else { 24.0 };
                                    let filter_w = (box_w - 72.0 - clear_w).max(80.0);
                                    ui.add(
                                        egui::TextEdit::singleline(&mut slot.file_filter)
                                            .hint_text("フィルタ (ファイル名絞り込み)...")
                                            .desired_width(filter_w),
                                    );
                                    if !slot.file_filter.is_empty()
                                        && ui
                                            .small_button("×")
                                            .on_hover_text("フィルタをクリア")
                                            .clicked()
                                    {
                                        slot.file_filter.clear();
                                    }
                                    ui.weak(count_text);
                                });

                                let selected_display = if slot.filename.is_empty() {
                                    format!("ファイルを選択 ({}件)", filtered_files.len())
                                } else {
                                    slot.filename.clone()
                                };
                                egui::ComboBox::from_id_salt(format!(
                                    "ref_img_choices_{}",
                                    slot.node_id
                                ))
                                .width(box_w)
                                .height(340.0)
                                .truncate()
                                .selected_text(selected_display)
                                .show_ui(ui, |ui| {
                                    ui.set_max_width(box_w);
                                    let mut shown = 0usize;
                                    for cand in &filtered_files {
                                        let is_cur = slot.filename == *cand;
                                        if ui.selectable_label(is_cur, cand).clicked() {
                                            select_list_req = Some((
                                                slot.node_id.clone(),
                                                cand.clone(),
                                                slot.folder_type.clone(),
                                            ));
                                        }
                                        shown += 1;
                                        if shown >= 250 {
                                            ui.weak("（250件超: 上のフィルタ欄で絞り込んでください）");
                                            break;
                                        }
                                    }
                                    if shown == 0 {
                                        ui.weak("一致するファイルがありません");
                                    }
                                });
                            }

                            // Manual path / filename bar + direct local file picker
                            ui.horizontal(|ui| {
                                let manual_w = (card_content_w - 108.0).max(70.0);
                                let resp = ui.add(
                                    egui::TextEdit::singleline(&mut slot.filename)
                                        .hint_text("ファイル名 または ローカル画像パス...")
                                        .desired_width(manual_w),
                                );
                                if resp.lost_focus()
                                    && ui.input(|i| i.key_pressed(egui::Key::Enter))
                                {
                                    reload_req = Some((
                                        slot.node_id.clone(),
                                        slot.filename.clone(),
                                        slot.folder_type.clone(),
                                    ));
                                }
                                if ui.small_button("読込").clicked() {
                                    reload_req = Some((
                                        slot.node_id.clone(),
                                        slot.filename.clone(),
                                        slot.folder_type.clone(),
                                    ));
                                }
                                if ui
                                    .small_button("参照...")
                                    .on_hover_text(
                                        "ローカルPC上の画像ファイルを直接選んでプレビューします",
                                    )
                                    .clicked()
                                {
                                    pick_file_req = Some(slot.node_id.clone());
                                }
                            });
                        });
                    ui.add_space(4.0);
                }

                if let Some((nid, fname, ftype)) = select_list_req {
                    app.select_ref_image_from_list(nid, fname, ftype, ctx);
                }
                if let Some((nid, fname, ftype)) = reload_req {
                    app.load_reference_image_slot(nid, fname, ftype, ctx);
                }
                if let Some(nid) = pick_file_req {
                    app.pick_local_file_for_ref_slot(nid, ctx);
                }
                if let Some(nid) = zoom_req {
                    app.zoomed_ref_node_id = Some(nid);
                }
            }

            ui.separator();

            // ================================================================
            // 2. Node Connection Map (Flow order + non-overlapping hover lines)
            // ================================================================
            let summaries = app
                .current_inspection
                .as_ref()
                .map(|i| i.node_summaries.clone())
                .unwrap_or_default();

            egui::CollapsingHeader::new(format!("ノード接続マップ ({} ノード)", summaries.len()))
                .default_open(false)
                .show(ui, |ui| {
                    if summaries.is_empty() {
                        ui.weak("ワークフローを選択すると接続構造が表示されます。");
                    } else {
                        draw_node_connection_map(app, ui, &summaries);
                    }
                });

            ui.separator();

            // ================================================================
            // 3. Target Prompt Nodes & Fallback API JSON Configuration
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
                                    "{} (#{}.{})",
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

                            if !candidate.downstream_connections.is_empty() {
                                let dests = candidate
                                    .downstream_connections
                                    .iter()
                                    .map(|c| {
                                        format!("#{} ({}).{}", c.target_node_id, c.target_title, c.target_input_name)
                                    })
                                    .collect::<Vec<_>>()
                                    .join(", ");
                                ui.label(
                                    egui::RichText::new(format!("    → {}", dests))
                                        .small()
                                        .color(egui::Color32::from_gray(155)),
                                );
                            }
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
                            .on_hover_text(
                                "ComfyUI の Export (API) で保存した JSON をこのワークフローに紐付けます",
                            )
                            .clicked()
                        {
                            app.import_fallback_api_from_file();
                        }
                        if ui
                            .small_button("直近履歴から API 取得")
                            .on_hover_text(
                                "ComfyUI Web UI で直前に実行した /history から変換済み API グラフを取り込みます",
                            )
                            .clicked()
                        {
                            app.import_fallback_api_from_history(ctx);
                        }
                    });
                });

            ui.separator();

            // ================================================================
            // 4. Saved Prompts Library (SQLite per workflow)
            // ================================================================
            ui.heading("保存済みプロンプト (DB)");
            if app.current_workflow.is_none() {
                ui.weak("ワークフローを選択すると、そのワークフロー専用の保存済みプロンプトが表示されます。");
                return;
            }

            let mut filter_changed = false;
            ui.horizontal(|ui| {
                let search_w = (panel_inner_w - 44.0).max(100.0);
                let search = ui.add(
                    egui::TextEdit::singleline(&mut app.prompt_search_query)
                        .hint_text("検索 (タイトル・メモ・タグ・英語)...")
                        .desired_width(search_w),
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

/// Renders a topologically sorted node list with a left connection gutter.
/// To prevent spaghetti overlaps, lines are drawn ONLY for the hovered (or click-pinned)
/// node: upstream incoming links in cyan, downstream outgoing links in amber, each on its own lane.
fn draw_node_connection_map(
    app: &mut ComfyPromptStudioApp,
    ui: &mut egui::Ui,
    summaries: &[WorkflowNodeSummary],
) {
    ui.horizontal_wrapped(|ui| {
        ui.small("ホバーまたはクリック固定で接続線を表示（");
        ui.colored_label(egui::Color32::from_rgb(90, 205, 225), "■上流");
        ui.colored_label(egui::Color32::from_rgb(245, 175, 75), "■下流");
        ui.small("）");
        if app.pinned_graph_node_id.is_some() && ui.small_button("固定解除").clicked() {
            app.pinned_graph_node_id = None;
        }
    });

    let gutter_w = 28.0_f32;
    let color_up = egui::Color32::from_rgb(90, 205, 225);
    let color_down = egui::Color32::from_rgb(245, 175, 75);
    let color_focus = egui::Color32::from_rgb(130, 170, 255);

    // Precompute previous-frame focus to color related rows smoothly.
    let active_focus = app.pinned_graph_node_id.clone();
    let mut active_upstreams: HashSet<String> = HashSet::new();
    let mut active_downstreams: HashMap<String, Vec<String>> = HashMap::new();
    if let Some(ref fid) = active_focus {
        if let Some(s) = summaries.iter().find(|n| &n.node_id == fid) {
            for u in &s.upstream_node_ids {
                active_upstreams.insert(u.clone());
            }
            for d in &s.downstream {
                active_downstreams
                    .entry(d.target_node_id.clone())
                    .or_default()
                    .push(d.target_input_name.clone());
            }
        }
    }

    let mut row_rects: HashMap<String, egui::Rect> = HashMap::new();
    let mut hovered_id: Option<String> = None;
    let mut clicked_id: Option<String> = None;

    for node in summaries {
        let is_focus = active_focus.as_deref() == Some(node.node_id.as_str());
        let is_up = active_upstreams.contains(&node.node_id);
        let down_ports = active_downstreams.get(&node.node_id);

        let bg = if is_focus {
            egui::Color32::from_rgba_unmultiplied(80, 120, 210, 55)
        } else if is_up {
            egui::Color32::from_rgba_unmultiplied(70, 185, 205, 35)
        } else if down_ports.is_some() {
            egui::Color32::from_rgba_unmultiplied(235, 165, 65, 35)
        } else {
            egui::Color32::TRANSPARENT
        };

        let row_resp = ui.horizontal(|ui| {
            let (gutter_rect, _) =
                ui.allocate_exact_size(egui::vec2(gutter_w, 20.0), egui::Sense::hover());
            let mut card_resp = egui::Frame::NONE
                .fill(bg)
                .corner_radius(egui::CornerRadius::same(3))
                .inner_margin(egui::Margin::symmetric(4, 2))
                .show(ui, |ui| {
                    ui.set_width((ui.available_width()).max(80.0));
                    ui.horizontal(|ui| {
                        let badge = if node.is_image_node {
                            "🖼"
                        } else if node.is_prompt_node {
                            "📝"
                        } else {
                            "•"
                        };
                        ui.small(badge);
                        ui.label(
                            egui::RichText::new(format!("#{} {}", node.node_id, node.title))
                                .small()
                                .strong(),
                        );
                        if let Some(ports) = down_ports {
                            ui.colored_label(
                                color_down,
                                egui::RichText::new(format!(".{}", ports.join(", ."))).small(),
                            );
                        } else if !node.downstream.is_empty() {
                            let first = &node.downstream[0];
                            let extra = if node.downstream.len() > 1 {
                                format!(" +{}", node.downstream.len() - 1)
                            } else {
                                String::new()
                            };
                            ui.label(
                                egui::RichText::new(format!(
                                    "→ #{}.{}{}",
                                    first.target_node_id, first.target_input_name, extra
                                ))
                                .small()
                                .color(egui::Color32::from_gray(145)),
                            );
                        }
                    });
                })
                .response;

            card_resp = card_resp.interact(egui::Sense::click());
            let full_rect = gutter_rect.union(card_resp.rect);
            (gutter_rect, full_rect, card_resp)
        });

        let (gutter_rect, _full_rect, card_resp) = row_resp.inner;
        row_rects.insert(node.node_id.clone(), gutter_rect);

        if card_resp.hovered() {
            hovered_id = Some(node.node_id.clone());
        }
        if card_resp.clicked() {
            clicked_id = Some(node.node_id.clone());
        }
    }

    if let Some(cid) = clicked_id {
        if app.pinned_graph_node_id.as_deref() == Some(cid.as_str()) {
            app.pinned_graph_node_id = None;
        } else {
            app.pinned_graph_node_id = Some(cid);
        }
    }

    // Draw non-overlapping orthogonal connection lines in the left gutter for hovered or pinned node.
    let draw_focus = hovered_id.or_else(|| app.pinned_graph_node_id.clone());
    let painter = ui.painter();

    // Subtle anchor dots for all rows
    for (nid, rect) in &row_rects {
        let dot_pos = egui::pos2(rect.right() - 4.0, rect.center().y);
        let is_f = draw_focus.as_deref() == Some(nid.as_str());
        painter.circle_filled(
            dot_pos,
            if is_f { 3.2 } else { 1.8 },
            if is_f {
                color_focus
            } else {
                egui::Color32::from_gray(95)
            },
        );
    }

    if let Some(ref fid) = draw_focus {
        if let (Some(focus_node), Some(focus_rect)) = (
            summaries.iter().find(|n| &n.node_id == fid),
            row_rects.get(fid),
        ) {
            let mut lane_idx = 0usize;
            let anchor_x = focus_rect.right() - 4.0;
            let focus_y = focus_rect.center().y;

            // Upstream -> Focus (cyan)
            for up_id in &focus_node.upstream_node_ids {
                if let Some(up_rect) = row_rects.get(up_id) {
                    let lane_x = (anchor_x - 6.0 - (lane_idx as f32 * 4.5)).max(focus_rect.left() + 2.0);
                    lane_idx += 1;
                    let start_y = up_rect.center().y;
                    let stroke = egui::Stroke::new(1.6, color_up);
                    painter.line_segment([egui::pos2(anchor_x, start_y), egui::pos2(lane_x, start_y)], stroke);
                    painter.line_segment([egui::pos2(lane_x, start_y), egui::pos2(lane_x, focus_y)], stroke);
                    painter.line_segment([egui::pos2(lane_x, focus_y), egui::pos2(anchor_x, focus_y)], stroke);
                    painter.circle_filled(egui::pos2(anchor_x, start_y), 2.5, color_up);
                }
            }

            // Focus -> Downstream (amber)
            let mut seen_targets: HashSet<String> = HashSet::new();
            for edge in &focus_node.downstream {
                if !seen_targets.insert(edge.target_node_id.clone()) {
                    continue;
                }
                if let Some(dn_rect) = row_rects.get(&edge.target_node_id) {
                    let lane_x = (anchor_x - 6.0 - (lane_idx as f32 * 4.5)).max(focus_rect.left() + 2.0);
                    lane_idx += 1;
                    let end_y = dn_rect.center().y;
                    let stroke = egui::Stroke::new(1.6, color_down);
                    painter.line_segment([egui::pos2(anchor_x, focus_y), egui::pos2(lane_x, focus_y)], stroke);
                    painter.line_segment([egui::pos2(lane_x, focus_y), egui::pos2(lane_x, end_y)], stroke);
                    painter.line_segment([egui::pos2(lane_x, end_y), egui::pos2(anchor_x, end_y)], stroke);
                    painter.circle_filled(egui::pos2(anchor_x, end_y), 2.8, color_down);
                }
            }
        }
    }
}
